//! Checks interaction cardinalities stored in portable Argent artifacts.
//! The checks cover valid bounds and the range shapes supported by the current
//! compiler and runtime.

use thiserror::Error;

use crate::{Artifact, CardinalityArtifact, EmitArtifact, EntryKindArtifact};

/// Maximum range cardinality accepted by Argent compilers and runtimes.
///
/// Keeping the limit in the portable artifact layer prevents compiler and
/// consumer implementations from drifting on generated-loop resource bounds.
pub const MAX_ENTRY_RANGE_CARDINALITY: i64 = 512;

/// Invalid or currently unsupported entry cardinality in an Argent artifact.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ArtifactCardinalityError {
    #[error(
        "entry `{actor}::{entry}` has invalid cardinality {minimum}..={maximum} for {section} `{handle}`"
    )]
    InvalidRange {
        actor: String,
        entry: String,
        section: &'static str,
        handle: String,
        minimum: i64,
        maximum: i64,
    },
    #[error("entry `{actor}::{entry}` uses unsupported ranged {section} interaction `{handle}`")]
    UnsupportedRange {
        actor: String,
        entry: String,
        section: &'static str,
        handle: String,
    },
}

impl Artifact {
    /// Checks that every interaction range has valid bounds and uses a
    /// cardinality shape supported by the current compiler and runtime.
    ///
    /// A leader entry may have at most one ranged consume and at most one
    /// ranged emit. A ranged emit must resolve to one actor, not an actor union
    /// or actor-enum domain. Delegate consumes, observe inputs and outputs, and
    /// spawn outputs must be singletons.
    ///
    /// Transaction-specific input and output counts are checked when a runtime
    /// context is bound.
    pub fn check_cardinality_consistency(&self) -> Result<(), ArtifactCardinalityError> {
        for actor in &self.argent.actors {
            for entry in &actor.entries {
                let check = |section, handle: &str, cardinality| {
                    if let CardinalityArtifact::Range { minimum, maximum } = cardinality
                        && (minimum < 0
                            || minimum > maximum
                            || maximum > MAX_ENTRY_RANGE_CARDINALITY)
                    {
                        return Err(ArtifactCardinalityError::InvalidRange {
                            actor: actor.name.clone(),
                            entry: entry.name.clone(),
                            section,
                            handle: handle.to_string(),
                            minimum,
                            maximum,
                        });
                    }
                    Ok(())
                };
                let reject_unsupported_range = |section, handle: &str, cardinality| {
                    check(section, handle, cardinality)?;
                    if matches!(cardinality, CardinalityArtifact::Range { .. }) {
                        return Err(ArtifactCardinalityError::UnsupportedRange {
                            actor: actor.name.clone(),
                            entry: entry.name.clone(),
                            section,
                            handle: handle.to_string(),
                        });
                    }
                    Ok(())
                };

                let mut has_consume_range = false;
                for consume in &entry.consumes {
                    if entry.kind == EntryKindArtifact::Delegate {
                        reject_unsupported_range(
                            "delegate consume",
                            &consume.name,
                            consume.cardinality,
                        )?;
                    } else {
                        check("consume", &consume.name, consume.cardinality)?;
                        if matches!(consume.cardinality, CardinalityArtifact::Range { .. }) {
                            if has_consume_range {
                                reject_unsupported_range(
                                    "consume",
                                    &consume.name,
                                    consume.cardinality,
                                )?;
                            }
                            has_consume_range = true;
                        }
                    }
                }
                if let EmitArtifact::Outputs { outputs } = &entry.emits {
                    let mut has_emit_range = false;
                    for output in outputs {
                        check("emit", &output.name, output.cardinality)?;
                        if matches!(output.cardinality, CardinalityArtifact::Range { .. }) {
                            if has_emit_range || output.actors.len() != 1 {
                                reject_unsupported_range("emit", &output.name, output.cardinality)?;
                            }
                            has_emit_range = true;
                        }
                    }
                }
                for observe in &entry.observes {
                    for input in &observe.inputs {
                        reject_unsupported_range(
                            "observed input",
                            &format!("{}.{}", observe.name, input.name),
                            input.cardinality,
                        )?;
                    }
                    for output in &observe.outputs {
                        reject_unsupported_range(
                            "observed output",
                            &format!("{}.{}", observe.name, output.name),
                            output.cardinality,
                        )?;
                    }
                }
                for spawn in &entry.spawns {
                    for output in &spawn.outputs {
                        reject_unsupported_range(
                            "spawn output",
                            &format!("{}.{}", spawn.name, output.name),
                            output.cardinality,
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
}
