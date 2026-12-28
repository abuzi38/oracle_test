# Fifty4 per-job answer rewards

Profile `oracle-fifty-atomic/4` adds a final integer field `rewardSompi` to
`Job50State`. The job builder reads the integer `reward_sompi` from the
manifest. Nodes must match the manifest to the committed state before
participating. The contract binds the manifest hash and reward independently.
It does not parse JSON.

| Transition | Rule |
| --- | --- |
| Genesis and activation | Fund 101 KAS. Commit to a reward between 100,000,000 and 200,000,000 sompi inclusive. |
| Admission | Require the previous balance to equal 101 KAS minus the recorded answer count times the reward. Pay one reward to the answering node at output 4 and subtract it from the continuing job. |
| Finalization | Check the same balance for up to 50 answers. Return the remaining job balance to the wallet or caller under the existing pledge and anchor rules. |
| Inspection and reclamation | Preserve all job fields on inspection. Reclaim the terminal 1 KAS anchor under the existing authority rules. |

Every entry authenticates the original script with the same reward. Every
continuation preserves the reward. At 50 answers even the maximum reward
leaves 1 KAS in the job. At the minimum it leaves 51 KAS. Changing the
reward requires a new job.

This profile retains Fifty3 server-clock scheduling. The chain does not
attest wall-clock timing. StakeV5 and JobPledge are unchanged. Existing
Fifty2 and Fifty3 jobs keep their original programs and 2 KAS rewards.

Run the commands in `provenance.json` from the project root using the pinned
Argent compiler. Verify the resulting files with `sha256sum -c SHA256SUMS`
from this directory. Compilation and local validation are separate from
public-network acceptance.
