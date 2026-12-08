//! Verification of app-local actor identity from compiled Sil template frames.

use std::fmt;

use thiserror::Error;

use crate::{ActorArtifact, Artifact, SilContractArtifact};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TemplateFrameLengths {
    pub prefix: usize,
    pub state: usize,
    pub suffix: usize,
    pub total: usize,
}

impl fmt::Display for TemplateFrameLengths {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "prefix length {}, state length {}, suffix length {}, total length {}",
            self.prefix, self.state, self.suffix, self.total
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum TemplateFrameVerificationError {
    #[error("actor `{actor}` references missing embedded Sil contract `{contract}`")]
    MissingContract { actor: String, contract: String },
    #[error(
        "actor `{actor}` contract `{contract}` has an invalid compiled state span: offset {offset}, state length {state_len}, total length {total_len}"
    )]
    InvalidStateSpan {
        actor: String,
        contract: String,
        offset: usize,
        state_len: usize,
        total_len: usize,
    },
    #[error(
        "conservative frame rule found an ambiguity between actors `{first_actor}` ({first_frame}) and `{second_actor}` ({second_frame})"
    )]
    Ambiguous {
        first_actor: String,
        first_frame: TemplateFrameLengths,
        second_actor: String,
        second_frame: TemplateFrameLengths,
    },
}

struct ActorFrame<'a> {
    actor: &'a str,
    prefix: &'a [u8],
    state_len: usize,
    suffix: &'a [u8],
    total_len: usize,
}

impl ActorFrame<'_> {
    fn lengths(&self) -> TemplateFrameLengths {
        TemplateFrameLengths {
            prefix: self.prefix.len(),
            state: self.state_len,
            suffix: self.suffix.len(),
            total: self.total_len,
        }
    }

    fn conflicts_with(&self, other: &Self) -> bool {
        self.total_len == other.total_len
            && (self.prefix.starts_with(other.prefix) || other.prefix.starts_with(self.prefix))
            && (self.suffix.ends_with(other.suffix) || other.suffix.ends_with(self.suffix))
    }
}

pub(crate) fn verify(artifact: &Artifact) -> Result<(), TemplateFrameVerificationError> {
    let mut actors = artifact.argent.actors.iter().collect::<Vec<_>>();
    actors.sort_by(|left, right| left.name.cmp(&right.name));

    let frames = actors
        .into_iter()
        .map(|actor| {
            let contract = artifact
                .sil_abi
                .contract(&actor.abi.contract)
                .ok_or_else(|| TemplateFrameVerificationError::MissingContract {
                    actor: actor.name.clone(),
                    contract: actor.abi.contract.clone(),
                })?;
            extract_frame(actor, contract)
        })
        .collect::<Result<Vec<_>, _>>()?;

    for (index, first) in frames.iter().enumerate() {
        for second in &frames[index + 1..] {
            if first.conflicts_with(second) {
                return Err(TemplateFrameVerificationError::Ambiguous {
                    first_actor: first.actor.to_string(),
                    first_frame: first.lengths(),
                    second_actor: second.actor.to_string(),
                    second_frame: second.lengths(),
                });
            }
        }
    }

    Ok(())
}

fn extract_frame<'a>(
    actor: &'a ActorArtifact,
    contract: &'a SilContractArtifact,
) -> Result<ActorFrame<'a>, TemplateFrameVerificationError> {
    let compiled = &contract.compiled;
    let offset = compiled.state_span.offset;
    let state_len = compiled.state_span.len;
    let total_len = compiled.bytecode.len();
    let Some(state_end) = offset
        .checked_add(state_len)
        .filter(|state_end| *state_end <= total_len)
    else {
        return Err(TemplateFrameVerificationError::InvalidStateSpan {
            actor: actor.name.clone(),
            contract: actor.abi.contract.clone(),
            offset,
            state_len,
            total_len,
        });
    };

    Ok(ActorFrame {
        actor: &actor.name,
        prefix: &compiled.bytecode[..offset],
        state_len,
        suffix: &compiled.bytecode[state_end..],
        total_len,
    })
}
