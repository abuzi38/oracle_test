use std::collections::BTreeMap;

use argent_artifact::{
    ActorArtifact, ActorTargetArtifact, CardinalityArtifact, CovenantIdSourceArtifact,
    EntryArtifact, EntryKindArtifact, ObserveArtifact, ObservedActorArtifact, SilContractArtifact,
    SilEntryArtifact, SpawnArtifact,
};
use kaspa_consensus_core::{
    Hash,
    constants::TX_VERSION_TOCCATA,
    hashing::covenant_id as rk_hashing,
    subnets::SubnetworkId,
    tx::{
        CovenantBinding, MutableTransaction, ScriptPublicKey, Transaction, TransactionInput,
        TransactionOutput,
    },
};
use kaspa_txscript::{pay_to_script_hash_script, pay_to_script_hash_signature_script_with_flags};
use silverscript_abi::encode_entry_sig_script;

use crate::{
    ActorInput, ActorPath, Artifact, ArtifactValue, BuilderError, BuilderResult, ContextInput,
    ContextOutput, ContractRef, EntryArgs, HiddenArgContexts, InputSigScript,
    ObservedCovenantContext, ObservedInput, ObservedOutput, OrdinaryInput, OutputCovenant,
    OutputOwner, OutputState, Side, SpawnedActorContext, StateContext, TxBuilder, TxContext,
    artifact_app_alias, covenant_engine_flags, execute_transaction_with_covenants,
};

type ResolvedObservations = BTreeMap<String, ObservedCovenantContext>;
type ResolvedSpawnActors = BTreeMap<(String, String), SpawnedActorContext>;

#[derive(Clone, Debug, PartialEq, Eq)]
struct ResolvedEntryArgs {
    values: Vec<ArtifactValue>,
    template_selectors: BTreeMap<String, String>,
}

#[derive(Default)]
struct GenesisGroup {
    output_indices: Vec<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum GenesisGroupName {
    Launch(String),
    Spawn(String),
}

impl GenesisGroupName {
    fn parse(path: &str) -> BuilderResult<Self> {
        let (namespace, name) = path
            .split_once("::")
            .ok_or_else(|| BuilderError::InvalidGenesisPath(path.to_string()))?;
        if name.is_empty() || name.contains("::") {
            return Err(BuilderError::InvalidGenesisPath(path.to_string()));
        }
        match namespace {
            "launch" => Ok(Self::Launch(name.to_string())),
            "spawn" => Ok(Self::Spawn(name.to_string())),
            _ => Err(BuilderError::InvalidGenesisPath(path.to_string())),
        }
    }

    fn path(&self) -> String {
        match self {
            Self::Launch(name) => format!("launch::{name}"),
            Self::Spawn(name) => format!("spawn::{name}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct GenesisGroupKey {
    authorizing_input: u16,
    name: GenesisGroupName,
}

impl GenesisGroupKey {
    fn parse(authorizing_input: u16, path: &str) -> BuilderResult<Self> {
        Ok(Self {
            authorizing_input,
            name: GenesisGroupName::parse(path)?,
        })
    }
}

/// Artifact-bound working representation of a [`TxContext`].
///
/// Actor paths are resolved once into concrete app, contract, and entry
/// metadata while transaction ordering and transaction-wide fields are
/// preserved. Subsequent passes populate entry arguments, observations, and
/// hidden witnesses before the final signature scripts are assembled.
struct ResolveContext<'artifact, 'context, 'args> {
    inputs: Vec<ResolveInput<'artifact, 'context, 'args>>,
    outputs: Vec<ResolvedOutput<'artifact>>,
    lock_time: u64,
    subnetwork_id: SubnetworkId,
    gas: u64,
    payload: &'context [u8],
}

enum ResolveInput<'artifact, 'context, 'args> {
    Actor(ResolveActorInput<'artifact, 'context, 'args>),
    Ordinary(&'context OrdinaryInput<'args>),
}

struct ResolveActorInput<'artifact, 'context, 'args> {
    source: &'context ActorInput<'args>,
    artifact: &'artifact Artifact,
    actor: &'artifact ActorArtifact,
    contract_name: &'artifact str,
    contract: &'artifact SilContractArtifact,
    artifact_entry: &'artifact EntryArtifact,
    sil_entry: &'artifact SilEntryArtifact,
    args: Option<ResolvedEntryArgs>,
    observations: Option<ResolvedObservations>,
    spawned_actors: Option<ResolvedSpawnActors>,
    hidden_args: Option<Vec<ArtifactValue>>,
}

impl<'artifact> ResolveActorInput<'artifact, '_, '_> {
    fn contract_ref(&self) -> ContractRef<'artifact> {
        ContractRef {
            artifact: self.artifact,
            name: self.contract_name,
            contract: self.contract,
        }
    }
}

struct ResolvedActor<'artifact> {
    contract: ContractRef<'artifact>,
    state: BTreeMap<String, ArtifactValue>,
}

enum ResolvedOutputOwner<'artifact> {
    Actor(ResolvedActor<'artifact>),
    Spk(ScriptPublicKey),
}

enum ResolvedOutputBinding {
    Unbound,
    Existing(CovenantBinding),
    Genesis {
        binding: CovenantBinding,
        group: GenesisGroupName,
    },
}

impl ResolvedOutputBinding {
    fn covenant(&self) -> Option<CovenantBinding> {
        match self {
            Self::Unbound => None,
            Self::Existing(binding) | Self::Genesis { binding, .. } => Some(*binding),
        }
    }
}

struct ResolvedOutput<'artifact> {
    owner: ResolvedOutputOwner<'artifact>,
    binding: ResolvedOutputBinding,
    value: u64,
}

impl<'artifact> TxBuilder<'artifact> {
    fn bind_actor(&self, actor: &ActorPath) -> BuilderResult<ContractRef<'artifact>> {
        let app = actor
            .app
            .as_deref()
            .unwrap_or_else(|| self.bundle.primary_alias());
        let artifact = self.bundle.app(app)?;
        self.contract_ref_in_artifact(artifact, &actor.actor)
    }

    /// Bind every actor path to one canonical app and its verified artifact objects.
    fn bind_context<'context, 'args>(
        &self,
        context: &'context TxContext<'args>,
    ) -> BuilderResult<ResolveContext<'artifact, 'context, 'args>> {
        enum BoundOutputOwner<'a, 'c, 's> {
            Actor {
                path: &'c ActorPath,
                contract: ContractRef<'a>,
                state: &'c OutputState<'s>,
            },
            Spk(&'c ScriptPublicKey),
        }

        struct BoundOutput<'a, 'c, 's> {
            source: &'c ContextOutput<'s>,
            owner: BoundOutputOwner<'a, 'c, 's>,
        }

        // Bind input actors and entries to their verified artifact metadata.
        let mut inputs = Vec::with_capacity(context.inputs.len());
        for input in &context.inputs {
            match input {
                ContextInput::Actor(input) => {
                    let contract_ref = self.bind_actor(&input.actor)?;
                    let actor_ref =
                        self.actor_ref_in_artifact(contract_ref.artifact, &input.actor.actor)?;
                    let artifact_entry =
                        self.entry_ref_for_actor(actor_ref, &input.actor.actor, &input.entry.name)?;
                    let sil_entry =
                        contract_ref
                            .contract
                            .entry(&input.entry.name)
                            .ok_or_else(|| BuilderError::UnknownEntry {
                                actor: input.actor.to_string(),
                                entry: input.entry.name.clone(),
                            })?;
                    inputs.push(ResolveInput::Actor(ResolveActorInput {
                        source: input,
                        artifact: contract_ref.artifact,
                        actor: actor_ref.actor,
                        contract_name: contract_ref.name,
                        contract: contract_ref.contract,
                        artifact_entry,
                        sil_entry,
                        args: None,
                        observations: None,
                        spawned_actors: None,
                        hidden_args: None,
                    }));
                }
                ContextInput::Ordinary(input) => inputs.push(ResolveInput::Ordinary(input)),
            }
        }

        // Output phase 1: bind actors, validate genesis declarations, and collect their ordered groups.
        let mut bound_outputs = Vec::with_capacity(context.outputs.len());
        let mut genesis_groups = BTreeMap::<GenesisGroupKey, GenesisGroup>::new();
        for (output_index, output) in context.outputs.iter().enumerate() {
            if let OutputCovenant::Genesis {
                authorizing_input,
                subgroup,
            } = &output.covenant
            {
                if let OutputOwner::Actor { actor, state } = &output.owner
                    && state.is_deferred()
                {
                    return Err(BuilderError::GenesisOutputStateCallback {
                        output_index,
                        actor: actor.to_string(),
                    });
                }
                let group = GenesisGroupKey::parse(*authorizing_input, subgroup)?;
                let authorizer = inputs.get(usize::from(*authorizing_input)).ok_or(
                    BuilderError::GenesisAuthorizingInputOutOfRange {
                        authorizing_input: *authorizing_input,
                        input_count: inputs.len(),
                    },
                )?;
                if let GenesisGroupName::Spawn(spawn) = &group.name {
                    let ResolveInput::Actor(input) = authorizer else {
                        return Err(BuilderError::SpawnAuthorizingInputNotActor(
                            *authorizing_input,
                            spawn.clone(),
                        ));
                    };
                    if !input
                        .artifact_entry
                        .spawns
                        .iter()
                        .any(|declared| declared.name == *spawn)
                    {
                        return Err(BuilderError::UnknownSpawn(
                            *authorizing_input,
                            spawn.clone(),
                        ));
                    }
                }
                genesis_groups
                    .entry(group)
                    .or_default()
                    .output_indices
                    .push(output_index);
            } else if let (OutputOwner::Actor { actor, .. }, OutputCovenant::Unbound) =
                (&output.owner, &output.covenant)
            {
                return Err(BuilderError::UnboundActorOutput {
                    output_index,
                    actor: actor.to_string(),
                });
            }
            let owner = match &output.owner {
                OutputOwner::Actor { actor, state } => BoundOutputOwner::Actor {
                    path: actor,
                    contract: self.bind_actor(actor)?,
                    state,
                },
                OutputOwner::Spk(script_public_key) => BoundOutputOwner::Spk(script_public_key),
            };
            bound_outputs.push(BoundOutput {
                source: output,
                owner,
            });
        }

        // Output phase 2: derive every genesis covenant ID before evaluating deferred states.
        let mut state_context = StateContext::default();
        for (key, group) in &genesis_groups {
            let authorizing_input = context
                .inputs
                .get(usize::from(key.authorizing_input))
                .ok_or(BuilderError::GenesisAuthorizingInputOutOfRange {
                    authorizing_input: key.authorizing_input,
                    input_count: context.inputs.len(),
                })?;
            let outpoint = match authorizing_input {
                ContextInput::Actor(input) => input.outpoint,
                ContextInput::Ordinary(input) => input.outpoint,
            };
            let genesis_outputs = group
                .output_indices
                .iter()
                .map(|&output_index| {
                    let output = &bound_outputs[output_index];
                    let spk = match &output.owner {
                        BoundOutputOwner::Actor {
                            contract, state, ..
                        } => {
                            let OutputState::Static(state) = state else {
                                unreachable!("expected by output phase 1")
                            };
                            pay_to_script_hash_script(
                                &self.redeem_script_for_contract(*contract, state.clone())?,
                            )
                        }
                        BoundOutputOwner::Spk(spk) => (*spk).clone(),
                    };
                    let output_index = u32::try_from(output_index)
                        .map_err(|_| BuilderError::GenesisOutputIndexOverflow(output_index))?;
                    Ok((
                        output_index,
                        TransactionOutput::new(output.source.value, spk),
                    ))
                })
                .collect::<BuilderResult<Vec<_>>>()?;
            let covenant_id = rk_hashing::covenant_id(
                outpoint,
                genesis_outputs
                    .iter()
                    .map(|(index, output)| (*index, output)),
            );
            state_context.insert_genesis_covenant_id(
                key.authorizing_input,
                key.name.path(),
                covenant_id,
            );
        }

        // Output phase 3: attach resolved bindings and evaluate states against the complete genesis context.
        let mut outputs = Vec::with_capacity(bound_outputs.len());
        for (output_index, output) in bound_outputs.into_iter().enumerate() {
            let binding = match &output.source.covenant {
                OutputCovenant::Existing(binding) => ResolvedOutputBinding::Existing(*binding),
                OutputCovenant::Unbound => ResolvedOutputBinding::Unbound,
                OutputCovenant::Genesis {
                    authorizing_input,
                    subgroup,
                } => {
                    let group = GenesisGroupKey::parse(*authorizing_input, subgroup)?;
                    let covenant_id = state_context
                        .genesis_covenant_id(*authorizing_input, subgroup)
                        .expect("expected by output phase 2");
                    let binding = CovenantBinding::new(*authorizing_input, covenant_id);
                    ResolvedOutputBinding::Genesis {
                        binding,
                        group: group.name,
                    }
                }
            };
            let owner = match output.owner {
                BoundOutputOwner::Actor {
                    path,
                    contract,
                    state,
                } => ResolvedOutputOwner::Actor(ResolvedActor {
                    contract,
                    state: state.resolve(&state_context).map_err(|source| {
                        BuilderError::OutputStateCallback {
                            output_index,
                            actor: path.to_string(),
                            source,
                        }
                    })?,
                }),
                BoundOutputOwner::Spk(spk) => ResolvedOutputOwner::Spk(spk.clone()),
            };
            outputs.push(ResolvedOutput {
                owner,
                binding,
                value: output.source.value,
            });
        }

        Ok(ResolveContext {
            inputs,
            outputs,
            lock_time: context.lock_time,
            subnetwork_id: context.subnetwork_id,
            gas: context.gas,
            payload: &context.payload,
        })
    }

    /// Materialize the unsigned transaction described by `context`.
    ///
    /// All input sigscripts are empty. This is the single transaction view
    /// against which later resolution passes evaluate argument and sigscript
    /// callbacks.
    fn unsigned_transaction(
        &self,
        context: &ResolveContext<'artifact, '_, '_>,
    ) -> BuilderResult<MutableTransaction<Transaction>> {
        let mut inputs = Vec::with_capacity(context.inputs.len());
        let mut entries = Vec::with_capacity(context.inputs.len());

        for (input_index, input) in context.inputs.iter().enumerate() {
            match input {
                ResolveInput::Actor(input) => {
                    if input.source.utxo.covenant_id.is_none() {
                        return Err(BuilderError::MissingActorInputCovenantId {
                            input_index,
                            actor: input.source.actor.to_string(),
                        });
                    }
                    let expected_script =
                        pay_to_script_hash_script(&self.redeem_script_for_contract(
                            input.contract_ref(),
                            input.source.state.clone(),
                        )?);
                    if input.source.utxo.script_public_key != expected_script {
                        return Err(BuilderError::ActorInputScriptMismatch {
                            input_index,
                            actor: input.source.actor.to_string(),
                        });
                    }
                    inputs.push(TransactionInput::new_with_compute_budget(
                        input.source.outpoint,
                        Vec::new(),
                        input.source.sequence,
                        0,
                    ));
                    entries.push(input.source.utxo.clone());
                }
                ResolveInput::Ordinary(input) => {
                    inputs.push(TransactionInput::new_with_compute_budget(
                        input.outpoint,
                        Vec::new(),
                        input.sequence,
                        0,
                    ));
                    entries.push(input.utxo.clone());
                }
            }
        }

        let mut outputs = Vec::with_capacity(context.outputs.len());
        for output in &context.outputs {
            let script_public_key = match &output.owner {
                ResolvedOutputOwner::Actor(actor) => pay_to_script_hash_script(
                    &self.redeem_script_for_contract(actor.contract, actor.state.clone())?,
                ),
                ResolvedOutputOwner::Spk(spk) => spk.clone(),
            };
            outputs.push(TransactionOutput::with_covenant(
                output.value,
                script_public_key,
                output.binding.covenant(),
            ));
        }

        let transaction = Transaction::new(
            TX_VERSION_TOCCATA,
            inputs,
            outputs,
            context.lock_time,
            context.subnetwork_id,
            context.gas,
            context.payload.to_vec(),
        );
        Ok(MutableTransaction::with_entries(transaction, entries))
    }

    /// Resolve user-visible entry arguments for every actor input.
    ///
    /// Resolved values are stored on their corresponding inputs. Hidden
    /// arguments are filled by later passes over the same context.
    fn resolve_context_args(
        &self,
        context: &mut ResolveContext<'artifact, '_, '_>,
        unsigned: &MutableTransaction<Transaction>,
    ) -> BuilderResult<()> {
        for (input_index, input) in context.inputs.iter_mut().enumerate() {
            let ResolveInput::Actor(input) = input else {
                continue;
            };

            let expected_arg_count =
                input.sil_entry.params.len().checked_sub(input.artifact_entry.hidden_params.len()).ok_or_else(|| {
                    BuilderError::InvalidTransition {
                        actor: input.source.actor.to_string(),
                        entry: input.source.entry.name.clone(),
                        message: format!(
                            "artifact has {} hidden parameters but the Sil entry has {} total parameters",
                            input.artifact_entry.hidden_params.len(),
                            input.sil_entry.params.len()
                        ),
                    }
                })?;
            let source_args = match &input.source.entry.args {
                EntryArgs::Static(args) => args.clone(),
                EntryArgs::WithTransaction(build) => {
                    build(unsigned, input_index).map_err(|source| {
                        BuilderError::EntryArgsCallback {
                            input_index,
                            actor: input.source.actor.to_string(),
                            entry: input.source.entry.name.clone(),
                            source,
                        }
                    })?
                }
            };
            if source_args.len() != expected_arg_count {
                return Err(silverscript_abi::CodecError::WrongArgumentCount {
                    entry: format!("{}::{}", input.source.actor, input.source.entry.name),
                    expected: expected_arg_count,
                    actual: source_args.len(),
                }
                .into());
            }
            let (values, template_selectors) = self.lower_arg_values(
                &input.source.actor.actor,
                &input.source.entry.name,
                input.sil_entry,
                input.artifact_entry,
                source_args,
            )?;
            input.args = Some(ResolvedEntryArgs {
                values,
                template_selectors,
            });
        }

        Ok(())
    }

    /// Resolve every `observes` declaration from the concrete transaction
    /// inputs and outputs selected by its covenant id.
    fn resolve_context_observations(
        &self,
        context: &mut ResolveContext<'artifact, '_, '_>,
        unsigned: &MutableTransaction<Transaction>,
    ) -> BuilderResult<()> {
        for input_index in 0..context.inputs.len() {
            let ResolveInput::Actor(input) = &context.inputs[input_index] else {
                continue;
            };

            let args = input
                .args
                .as_ref()
                .expect("argument resolution precedes observation resolution");
            let mut observations = BTreeMap::new();

            for observe in &input.artifact_entry.observes {
                let covenant_id = observed_covenant_id(input.source, args, observe)?;
                let observation =
                    resolve_observation(context, unsigned, input.source, observe, covenant_id)?;
                observations.insert(observe.name.clone(), observation);
            }

            self.validate_observed_contexts(
                input.artifact,
                &input.source.actor.actor,
                &input.source.entry.name,
                input.artifact_entry,
                &observations,
            )?;
            let ResolveInput::Actor(input) = &mut context.inputs[input_index] else {
                unreachable!()
            };
            input.observations = Some(observations);
        }

        Ok(())
    }

    /// Resolve each declared spawn from its explicitly named genesis group.
    fn resolve_context_spawns(
        &self,
        context: &mut ResolveContext<'artifact, '_, '_>,
    ) -> BuilderResult<()> {
        for input_index in 0..context.inputs.len() {
            let ResolveInput::Actor(input) = &context.inputs[input_index] else {
                continue;
            };

            let mut spawned_actors = BTreeMap::new();
            let mut previous_first_output = None;
            for spawn in &input.artifact_entry.spawns {
                let authorizing_input = u16::try_from(input_index)
                    .map_err(|_| BuilderError::GenesisAuthorizingInputIndexOverflow(input_index))?;
                let key = GenesisGroupKey {
                    authorizing_input,
                    name: GenesisGroupName::Spawn(spawn.name.clone()),
                };
                let group = named_genesis_group(context, &key).ok_or_else(|| {
                    BuilderError::MissingSpawnGroup(input_index, spawn.name.clone())
                })?;
                let first_output = group.output_indices[0];
                if previous_first_output.is_some_and(|previous| previous >= first_output) {
                    return Err(BuilderError::InvalidSpawnGroup(
                        spawn.name.clone(),
                        "spawned genesis subgroups must appear in the input's `spawns` clause order (by first output index)"
                            .to_string(),
                    ));
                }
                previous_first_output = Some(first_output);
                spawned_actors.extend(self.resolve_spawn_group(context, input, spawn, &group)?);
            }

            let ResolveInput::Actor(input) = &mut context.inputs[input_index] else {
                unreachable!()
            };
            input.spawned_actors = Some(spawned_actors);
        }
        Ok(())
    }

    /// Validate one explicitly named genesis group against a spawn declaration.
    ///
    /// Validation requires the exact declared output count and, in declaration
    /// order, actor output metadata whose concrete actors expose the declared
    /// `actor_type<State>` handles. State values remain the generated script's
    /// responsibility.
    fn resolve_spawn_group(
        &self,
        context: &ResolveContext<'artifact, '_, '_>,
        input: &ResolveActorInput<'artifact, '_, '_>,
        spawn: &SpawnArtifact,
        group: &GenesisGroup,
    ) -> BuilderResult<ResolvedSpawnActors> {
        if group.output_indices.len() != spawn.outputs.len() {
            return Err(BuilderError::InvalidSpawnGroup(
                spawn.name.clone(),
                format!(
                    "expected {} outputs, found {}",
                    spawn.outputs.len(),
                    group.output_indices.len()
                ),
            ));
        }

        let mut spawned_actors = BTreeMap::new();
        for (output, &output_index) in spawn.outputs.iter().zip(&group.output_indices) {
            let resolved_output = &context.outputs[output_index];
            let ResolvedOutputOwner::Actor(actor) = &resolved_output.owner else {
                return Err(BuilderError::InvalidSpawnGroup(
                    spawn.name.clone(),
                    format!(
                        "output `{}` at transaction index {output_index} has no actor metadata",
                        output.name
                    ),
                ));
            };
            let actor_name = actor.contract.name;
            let target_matches = if let Some(ActorTargetArtifact::StaticActor {
                app,
                actor: target_actor,
            }) = &output.target
            {
                let expected = self.observed_contract_ref(input.artifact, app, target_actor)?;
                actor.contract.artifact.app == expected.artifact.app
                    && actor_name == expected.name
                    && actor.contract.contract.compiled.template_hash
                        == expected.contract.compiled.template_hash
            } else if input
                .artifact
                .argent
                .actors
                .iter()
                .any(|actor| actor.name == output.actor)
            {
                let expected = self.contract_in_artifact(input.artifact, &output.actor)?;
                actor.contract.contract.compiled.template_hash == expected.compiled.template_hash
            } else {
                let expected = dynamic_spawn_actor_type_handle(input, &output.actor)?;
                let found = match self.actor_type_handle_in_artifact(
                    actor.contract.artifact,
                    actor_name,
                    &output.state,
                ) {
                    Ok(handle) => handle,
                    Err(BuilderError::MissingActorTypeHandle { .. }) => {
                        return Err(BuilderError::InvalidSpawnGroup(
                            spawn.name.clone(),
                            format!(
                                "output `{}` actor `{}::{actor_name}` does not expose actor_type<{}>",
                                output.name,
                                artifact_app_alias(&actor.contract.artifact.app),
                                output.state
                            ),
                        ));
                    }
                    Err(error) => return Err(error),
                };
                found == expected
            };
            if !target_matches {
                return Err(BuilderError::InvalidSpawnGroup(
                    spawn.name.clone(),
                    format!(
                        "output `{}` actor `{}::{actor_name}` does not match `{}`",
                        output.name,
                        artifact_app_alias(&actor.contract.artifact.app),
                        output.actor
                    ),
                ));
            }
            spawned_actors.insert(
                (spawn.name.clone(), output.name.clone()),
                SpawnedActorContext {
                    app: artifact_app_alias(&actor.contract.artifact.app),
                    actor: actor_name.to_string(),
                    output_index,
                },
            );
        }
        Ok(spawned_actors)
    }

    /// Resolve compiler-generated arguments from artifact-local routes and the
    /// concrete observed actors selected by the transaction.
    fn resolve_context_hidden_args(
        &self,
        context: &mut ResolveContext<'artifact, '_, '_>,
    ) -> BuilderResult<()> {
        for input in &mut context.inputs {
            let ResolveInput::Actor(input) = input else {
                continue;
            };

            let args = input
                .args
                .as_ref()
                .expect("argument resolution precedes hidden-argument resolution");
            let observations = input
                .observations
                .as_ref()
                .expect("observation resolution precedes hidden-argument resolution");
            let spawned_actors = input
                .spawned_actors
                .as_ref()
                .expect("spawn resolution precedes hidden-argument resolution");
            input.hidden_args = Some(self.resolve_hidden_args_in_artifact(
                input.contract_ref(),
                input.artifact_entry,
                &input.source.state,
                &args.template_selectors,
                HiddenArgContexts {
                    observed: Some(observations),
                    spawned: Some(spawned_actors),
                },
            )?);
        }

        Ok(())
    }

    /// Enforce the current-covenant input shape carried by leader-actor metadata.
    ///
    /// A leader entry of a leader actor may share its covenant ID only with
    /// the sum of its declared singleton and ranged consumes. The generated
    /// script enforces the same interval; this pass reports the source-level
    /// reason before callbacks and script execution obscure it.
    fn validate_leader_actor_input_counts(
        &self,
        context: &ResolveContext<'artifact, '_, '_>,
    ) -> BuilderResult<()> {
        for (input_index, input) in context.inputs.iter().enumerate() {
            let ResolveInput::Actor(input) = input else {
                continue;
            };
            if input.artifact_entry.kind != EntryKindArtifact::Leader {
                continue;
            }
            if input.actor.leader_for.is_empty() {
                continue;
            }
            let Some(covenant_id) = input.source.utxo.covenant_id else {
                continue;
            };

            let (minimum, maximum) = input
                .artifact_entry
                .consumes
                .iter()
                .try_fold((1usize, 1usize), |(minimum, maximum), consume| {
                    let (consume_minimum, consume_maximum) =
                        cardinality_bounds(consume.cardinality)?;
                    Some((
                        minimum.checked_add(consume_minimum)?,
                        maximum.checked_add(consume_maximum)?,
                    ))
                })
                .ok_or_else(|| BuilderError::InvalidTransition {
                    actor: input.source.actor.to_string(),
                    entry: input.source.entry.name.clone(),
                    message: "artifact contains invalid or overflowing consume cardinality"
                        .to_string(),
                })?;
            let found = context
                .inputs
                .iter()
                .filter(|candidate| match candidate {
                    ResolveInput::Actor(candidate) => {
                        candidate.source.utxo.covenant_id == Some(covenant_id)
                    }
                    ResolveInput::Ordinary(candidate) => {
                        candidate.utxo.covenant_id == Some(covenant_id)
                    }
                })
                .count();
            if found < minimum || found > maximum {
                let leader_for = input
                    .actor
                    .leader_for
                    .iter()
                    .map(|reason| format!("{}::{}", reason.actor, reason.entry))
                    .collect();
                if minimum == maximum {
                    return Err(BuilderError::LeaderActorInputCountMismatch {
                        input_index,
                        actor: input.source.actor.to_string(),
                        entry: input.source.entry.name.clone(),
                        expected: minimum,
                        found,
                        leader_for,
                    });
                }
                return Err(BuilderError::LeaderActorInputCardinalityMismatch {
                    input_index,
                    actor: input.source.actor.to_string(),
                    entry: input.source.entry.name.clone(),
                    minimum,
                    maximum,
                    found,
                    leader_for,
                });
            }
        }
        Ok(())
    }

    /// Build, validate, and finalize the transaction described by `context`.
    ///
    /// Artifact-local routes and concrete observed actors supply all
    /// compiler-generated witness arguments.
    pub fn build(&self, context: &TxContext<'_>) -> BuilderResult<Transaction> {
        self.build_external(context, true)
    }

    /// Local external-wallet preparation only. Resolves the exact compiler ABI
    /// witness but skips signature verification until wallet approval returns.
    /// Consumers must verify every input with the VM before any submission.
    pub fn build_unsigned(&self, context: &TxContext<'_>) -> BuilderResult<Transaction> {
        self.build_external(context, false)
    }

    fn build_external(&self, context: &TxContext<'_>, execute: bool) -> BuilderResult<Transaction> {
        let mut context = self.bind_context(context)?;
        let unsigned = self.unsigned_transaction(&context)?;
        self.validate_leader_actor_input_counts(&context)?;
        self.resolve_context_args(&mut context, &unsigned)?;
        self.resolve_context_observations(&mut context, &unsigned)?;
        self.resolve_context_spawns(&mut context)?;
        self.resolve_context_hidden_args(&mut context)?;
        let mut signature_scripts = Vec::with_capacity(context.inputs.len());

        for (input_index, input) in context.inputs.iter().enumerate() {
            let signature_script = match input {
                ResolveInput::Actor(input) => {
                    let mut args = input
                        .args
                        .as_ref()
                        .expect("argument resolution precedes sigscript construction")
                        .values
                        .clone();
                    args.extend(
                        input
                            .hidden_args
                            .as_ref()
                            .expect("hidden-argument resolution precedes sigscript construction")
                            .iter()
                            .cloned(),
                    );
                    let abi_script = encode_entry_sig_script(
                        &input.artifact.sil_abi,
                        input.contract_name,
                        input.contract,
                        &input.artifact_entry.name,
                        input.sil_entry,
                        &args,
                    )?;
                    pay_to_script_hash_signature_script_with_flags(
                        self.redeem_script_for_contract(
                            input.contract_ref(),
                            input.source.state.clone(),
                        )?,
                        abi_script,
                        covenant_engine_flags(),
                    )?
                }
                ResolveInput::Ordinary(input) => match &input.signature_script {
                    InputSigScript::Static(script) => script.clone(),
                    InputSigScript::WithTransaction(build) => build(&unsigned, input_index)
                        .map_err(|source| BuilderError::InputSigScriptCallback {
                            input_index,
                            source,
                        })?,
                },
            };
            signature_scripts.push(signature_script);
        }

        let mut transaction = unsigned.tx;
        for (input, signature_script) in transaction.inputs.iter_mut().zip(signature_scripts) {
            input.signature_script = signature_script;
        }
        let entries = unsigned
            .entries
            .into_iter()
            .map(|entry| entry.expect("context transaction inputs always carry UTXO entries"))
            .collect();
        if execute {
            execute_transaction_with_covenants(&mut transaction, entries)?;
        }
        Ok(transaction)
    }
}

fn cardinality_bounds(cardinality: CardinalityArtifact) -> Option<(usize, usize)> {
    match cardinality {
        CardinalityArtifact::One => Some((1, 1)),
        CardinalityArtifact::Range { minimum, maximum } if 0 <= minimum && minimum <= maximum => {
            Some((
                usize::try_from(minimum).ok()?,
                usize::try_from(maximum).ok()?,
            ))
        }
        CardinalityArtifact::Range { .. } => None,
    }
}

/// Collect one explicitly named genesis group in global output order.
fn named_genesis_group(
    context: &ResolveContext<'_, '_, '_>,
    key: &GenesisGroupKey,
) -> Option<GenesisGroup> {
    let output_indices = context
        .outputs
        .iter()
        .enumerate()
        .filter_map(|(output_index, output)| match &output.binding {
            ResolvedOutputBinding::Genesis { binding, group }
                if binding.authorizing_input == key.authorizing_input && group == &key.name =>
            {
                Some(output_index)
            }
            _ => None,
        })
        .collect::<Vec<_>>();
    (!output_indices.is_empty()).then_some(GenesisGroup { output_indices })
}

/// Resolve a spawn actor expression from the input's source state or user
/// arguments into its concrete 32-byte actor-type handle.
fn dynamic_spawn_actor_type_handle(
    input: &ResolveActorInput<'_, '_, '_>,
    actor: &str,
) -> BuilderResult<Vec<u8>> {
    let args = input
        .args
        .as_ref()
        .expect("argument resolution precedes spawn resolution");
    let value = if let Some(field) = actor.strip_prefix("self.") {
        input.source.state.get(field)
    } else {
        input
            .sil_entry
            .params
            .iter()
            .take(args.values.len())
            .position(|param| param.name == actor)
            .and_then(|index| args.values.get(index))
    };
    let Some(ArtifactValue::Bytes(handle)) = value else {
        return Err(BuilderError::InvalidTransition {
            actor: input.source.actor.to_string(),
            entry: input.source.entry.name.clone(),
            message: format!(
                "spawn actor expression `{actor}` does not resolve to an actor-type handle"
            ),
        });
    };
    if handle.len() != 32 {
        return Err(BuilderError::InvalidTransition {
            actor: input.source.actor.to_string(),
            entry: input.source.entry.name.clone(),
            message: format!(
                "spawn actor expression `{actor}` resolved to {} bytes, expected 32",
                handle.len()
            ),
        });
    }
    Ok(handle.clone())
}

fn observed_covenant_id(
    input: &ActorInput<'_>,
    args: &ResolvedEntryArgs,
    observe: &ObserveArtifact,
) -> BuilderResult<Hash> {
    let value = match &observe.covenant_id_source {
        CovenantIdSourceArtifact::StateField { field } => {
            input
                .state
                .get(field)
                .ok_or_else(|| BuilderError::InvalidTransition {
                    actor: input.actor.to_string(),
                    entry: input.entry.name.clone(),
                    message: format!(
                        "observe `{}` references missing state field `{field}`",
                        observe.name
                    ),
                })?
        }
        CovenantIdSourceArtifact::EntryArgument { index } => {
            args.values
                .get(*index)
                .ok_or_else(|| BuilderError::InvalidTransition {
                    actor: input.actor.to_string(),
                    entry: input.entry.name.clone(),
                    message: format!(
                        "observe `{}` references missing entry argument {index}",
                        observe.name
                    ),
                })?
        }
    };
    let ArtifactValue::Bytes(bytes) = value else {
        return Err(BuilderError::InvalidObservedCovenantId {
            observe: observe.name.clone(),
        });
    };
    let bytes: [u8; 32] =
        bytes
            .as_slice()
            .try_into()
            .map_err(|_| BuilderError::InvalidObservedCovenantId {
                observe: observe.name.clone(),
            })?;
    Ok(Hash::from_bytes(bytes))
}

fn resolve_observation(
    context: &ResolveContext<'_, '_, '_>,
    unsigned: &MutableTransaction<Transaction>,
    input: &ActorInput<'_>,
    observe: &ObserveArtifact,
    covenant_id: Hash,
) -> BuilderResult<ObservedCovenantContext> {
    let matching_inputs = matching_observed_inputs(context, covenant_id);
    require_observed_count(
        &observe.name,
        Side::In,
        observe.inputs.len(),
        matching_inputs.len(),
    )?;
    let matching_outputs = matching_observed_outputs(unsigned, covenant_id);
    require_observed_count(
        &observe.name,
        Side::Out,
        observe.outputs.len(),
        matching_outputs.len(),
    )?;

    // Pair both sides positionally: covenant members are indexed by transaction
    // order, while emitted observe checks assign indexes in declaration order.
    let mut app = None;
    let mut inputs = BTreeMap::new();
    for (declaration, index) in observe.inputs.iter().zip(matching_inputs) {
        let (handle, observed) = resolve_observed_input(
            &observe.name,
            declaration,
            index,
            &context.inputs[index],
            &mut app,
        )?;
        inputs.insert(handle, observed);
    }
    let mut outputs = BTreeMap::new();
    for (declaration, index) in observe.outputs.iter().zip(matching_outputs) {
        let (handle, observed) = resolve_observed_output(
            &observe.name,
            declaration,
            index,
            &context.outputs[index],
            &mut app,
        )?;
        outputs.insert(handle, observed);
    }

    let app = app.ok_or_else(|| BuilderError::InvalidTransition {
        actor: input.actor.to_string(),
        entry: input.entry.name.clone(),
        message: format!(
            "observe `{}` has no actor inputs or outputs from which to resolve an app",
            observe.name
        ),
    })?;
    Ok(ObservedCovenantContext {
        app,
        inputs,
        outputs,
    })
}

fn matching_observed_inputs(context: &ResolveContext<'_, '_, '_>, covenant_id: Hash) -> Vec<usize> {
    context
        .inputs
        .iter()
        .enumerate()
        .filter(|(_, candidate)| match candidate {
            ResolveInput::Actor(candidate) => {
                candidate.source.utxo.covenant_id == Some(covenant_id)
            }
            ResolveInput::Ordinary(candidate) => candidate.utxo.covenant_id == Some(covenant_id),
        })
        .map(|(index, _)| index)
        .collect()
}

fn matching_observed_outputs(
    unsigned: &MutableTransaction<Transaction>,
    covenant_id: Hash,
) -> Vec<usize> {
    unsigned
        .tx
        .outputs
        .iter()
        .enumerate()
        .filter(|(_, candidate)| {
            candidate
                .covenant
                .as_ref()
                .is_some_and(|binding| binding.covenant_id == covenant_id)
        })
        .map(|(index, _)| index)
        .collect()
}

fn require_observed_count(
    observe: &str,
    side: Side,
    expected: usize,
    found: usize,
) -> BuilderResult<()> {
    if found != expected {
        return Err(BuilderError::ObservedCountMismatch {
            observe: observe.to_string(),
            side,
            expected,
            found,
        });
    }
    Ok(())
}

fn resolve_observed_input(
    observe: &str,
    declaration: &ObservedActorArtifact,
    index: usize,
    candidate: &ResolveInput<'_, '_, '_>,
    app: &mut Option<String>,
) -> BuilderResult<(String, ObservedInput)> {
    let ResolveInput::Actor(candidate) = candidate else {
        return Err(BuilderError::MissingObservedActorMetadata {
            observe: observe.to_string(),
            side: Side::In,
            handle: declaration.name.clone(),
            index,
        });
    };
    merge_observed_app(observe, app, &artifact_app_alias(&candidate.artifact.app))?;
    Ok((
        declaration.name.clone(),
        ObservedInput {
            actor: candidate.source.actor.actor.clone(),
            state: candidate.source.state.clone(),
            utxo: candidate.source.utxo.clone(),
        },
    ))
}

fn resolve_observed_output(
    observe: &str,
    declaration: &ObservedActorArtifact,
    index: usize,
    candidate: &ResolvedOutput<'_>,
    app: &mut Option<String>,
) -> BuilderResult<(String, ObservedOutput)> {
    let ResolvedOutputOwner::Actor(actor) = &candidate.owner else {
        return Err(BuilderError::MissingObservedActorMetadata {
            observe: observe.to_string(),
            side: Side::Out,
            handle: declaration.name.clone(),
            index,
        });
    };
    merge_observed_app(
        observe,
        app,
        &artifact_app_alias(&actor.contract.artifact.app),
    )?;
    Ok((
        declaration.name.clone(),
        ObservedOutput {
            actor: actor.contract.name.to_string(),
            state: actor.state.clone(),
        },
    ))
}

fn merge_observed_app(
    observe: &str,
    app: &mut Option<String>,
    candidate: &str,
) -> BuilderResult<()> {
    match app {
        Some(expected) if expected != candidate => Err(BuilderError::ObservedAppMismatch {
            observe: observe.to_string(),
            expected: expected.clone(),
            found: candidate.to_string(),
        }),
        Some(_) => Ok(()),
        None => {
            *app = Some(candidate.to_string());
            Ok(())
        }
    }
}
