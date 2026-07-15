# Protocol Governance Contract

## Overview

`vinculum_governance` is a protocol-wide, stake-weighted proposal and voting
contract. It is distinct from the two existing governance-adjacent
mechanisms already in the workspace:

| Mechanism | Scope | Where it lives |
|---|---|---|
| Slash-approval governance | A single bond instance's slash requests only | `vinculum_bond::governance_approval` (see [governance.md](governance.md)) |
| Multi-signature proposals | Any operation, approved by a fixed M-of-N signer set | `vinculum_multisig` (see [multisig.md](multisig.md)) |
| **Protocol governance** | **Any protocol action, approved by stake-weighted vote** | **`vinculum_governance` (this document)** |

Approved proposals are queued into the existing `timelock` contract for
delayed execution — the first working consumer of that contract in the
workspace (`vinculum_bond` declares a `timelock` dependency but has never
called into it).

## Voting power

Voting power is **admin-assigned** via `set_voting_power(admin, voter,
weight)` rather than read live from a bond contract instance. This is a
deliberate choice: each identity's bond lives in its own contract instance
(discovered via `vinculum_registry`), so reading live stake would require a
multi-hop cross-contract call for every vote. Instead, voting power is meant
to be kept in sync by the same off-chain backend process that already
indexes `tier_changed` events to track reputation per identity (see
[architecture.md](architecture.md)) — the backend that already computes
reputation is the natural source of truth for voting weight too.

## Flow

1. **Initialize** (admin only): `initialize(admin, timelock, voting_period, quorum_bps, approval_bps, execution_delay)`. Quorum, approval, and voting period are fixed for the life of the instance, matching the existing slash-governance design.
2. **Assign voting power**: `set_voting_power(admin, voter, weight)`.
3. **Propose**: any address with nonzero voting power calls `propose(proposer, title, action_hash)`, where `action_hash` is a commitment to whatever off-chain-agreed action the proposal represents (mirroring the timelock's own opaque `op_hash` scheme — this contract does not interpret the action, only gates and queues it).
4. **Vote**: `vote(voter, proposal_id, support)` during the voting window. One vote per address per proposal, weighted by current voting power.
5. **Finalize**: once the voting deadline passes, anyone calls `finalize(proposal_id)`. If quorum and approval thresholds are met, the action is queued into the timelock and the proposal becomes `Approved`; otherwise it becomes `Rejected`.
6. **Execute**: once the timelock's delay has elapsed, the queued operation is executed on the timelock as usual. `mark_executed(proposal_id)` can then be called to reflect that in the proposal's own status for indexers/UIs.

## API

| Function | Auth | Description |
|----------|------|-------------|
| `initialize(admin, timelock, voting_period, quorum_bps, approval_bps, execution_delay)` | Admin | One-time setup. |
| `set_voting_power(admin, voter, weight)` | Admin | Assign/update a voter's weight. |
| `propose(proposer, title, action_hash)` | Proposer (must hold voting power) | Create a proposal. |
| `vote(voter, proposal_id, support)` | Voter (must hold voting power) | Cast a vote. |
| `finalize(proposal_id)` | — (permissionless) | Tally votes; queue into timelock if approved. |
| `cancel(admin, proposal_id)` | Admin | Cancel a still-pending proposal. |
| `mark_executed(proposal_id)` | — (permissionless) | Sync status once the timelock confirms execution. |
| `get_proposal(id)` / `get_vote(id, voter)` / `get_voting_power(voter)` / `get_total_voting_power()` / `get_quorum_config()` | — | Views. |

## Quorum and approval

- **Quorum**: `(for_votes + against_votes) * 10000 >= total_voting_power * quorum_bps`.
- **Approval**: `for_votes * 10000 >= (for_votes + against_votes) * approval_bps`.
- Both are cross-multiplied rather than divided, so they never divide by zero and never lose precision to truncation.

## Deployment requirement

For `finalize` to be able to queue approved proposals, the `timelock`
contract instance this governance contract points at **must have been
initialized with this governance contract's own address as its admin**:

```text
timelock.initialize(governance_contract_address)
```

Soroban automatically authorizes a contract's own sub-invocations (a
contract calling into another contract as itself needs no separate
signature), so the queue call inside `finalize` requires no extra wiring
beyond this one deployment step.

## Pause

Like every other Vinculum contract, `vinculum_governance` implements the
same multi-sig pause pattern (see [architecture.md](architecture.md#pause-mechanism)).
`propose`, `vote`, and `finalize` all check `require_not_paused`.
`cancel` intentionally does not, so a malformed or unsafe pending proposal
can still be cancelled by the admin while the contract is paused.

## Known simplifications

- Voting weight is captured **at the moment of voting**, not snapshotted at
  proposal creation. An admin updating a voter's weight mid-vote changes
  the weight of any *subsequent* vote from that address in the same
  proposal (a changed weight does not retroactively alter a vote already
  cast).
- `action_hash` is an opaque commitment; this contract does not decode or
  execute the underlying action. As with the timelock's own `op_hash`,
  correctness depends on off-chain agreement about what the hash commits to.
