#![no_std]
#![allow(
    deprecated,
    unused_imports,
    unused_variables,
    dead_code,
    unused_assignments,
    unused_mut,
    mismatched_lifetime_syntaxes,
    clippy::all,
    clippy::pedantic,
    clippy::nursery,
    clippy::cargo,
    clippy::restriction
)]

//! # Vinculum Governance
//!
//! Protocol-wide, stake-weighted proposal and voting contract.
//!
//! Unlike [`vinculum_bond`]'s embedded `governance_approval` module (which
//! only covers slash-approval for a single bond instance) or
//! [`vinculum_multisig`] (a fixed M-of-N signer set), this contract lets any
//! address with assigned voting power propose and vote on arbitrary
//! protocol actions. Approved proposals are queued into the shared
//! [`timelock`] contract for delayed execution — see
//! `docs/protocol-governance.md` for the full design and deployment notes.
//!
//! ## Voting power
//!
//! Voting power is assigned by the admin via [`VinculumGovernance::set_voting_power`]
//! rather than fetched live from a bond contract. In practice this is meant
//! to be kept in sync by the same off-chain backend process that already
//! indexes `tier_changed` events to track reputation per identity (see
//! `docs/architecture.md`), so voting weight mirrors bonded stake without
//! this contract needing a fragile cross-contract read of another identity's
//! bond instance.
//!
//! ## Deployment note
//!
//! For [`VinculumGovernance::finalize`] to be able to queue approved
//! proposals, the `timelock` contract instance this governance contract
//! points at must have been initialized with **this contract's own address**
//! as its admin (i.e. `timelock.initialize(governance_contract_address)`).
//! Soroban authorizes a contract's own sub-invocations automatically, so no
//! signature is required for the queue call itself.

use soroban_sdk::{
    contract, contractimpl, contracttype, panic_with_error, Address, BytesN, Env, String, Symbol,
};
use timelock::TimelockContractClient;
use vinculum_errors::ContractError;

mod pausable;

const STORAGE_TTL_EXTEND_TO: u32 = 31_536_000;
const BPS_DENOMINATOR: u32 = 10_000;

fn bump_instance_ttl(e: &Env) {
    e.storage()
        .instance()
        .extend_ttl(STORAGE_TTL_EXTEND_TO / 2, STORAGE_TTL_EXTEND_TO);
}

fn require_admin(e: &Env, admin: &Address) {
    let stored_admin: Address = e
        .storage()
        .instance()
        .get(&DataKey::Admin)
        .unwrap_or_else(|| panic_with_error!(e, ContractError::NotInitialized));
    if stored_admin != *admin {
        panic_with_error!(e, ContractError::NotAdmin);
    }
    admin.require_auth();
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u32)]
pub enum ProposalStatus {
    /// Voting window is open.
    Pending = 0,
    /// Voting passed quorum and approval thresholds; queued in the timelock.
    Approved = 1,
    /// Voting failed to reach quorum or the approval threshold.
    Rejected = 2,
    /// The queued timelock operation has been confirmed executed.
    Executed = 3,
    /// Cancelled by the admin before finalization.
    Cancelled = 4,
}

#[contracttype]
#[derive(Clone, Debug)]
pub struct GovernanceProposal {
    pub id: u64,
    pub proposer: Address,
    pub title: String,
    /// Commitment to the off-chain-agreed action payload, mirroring the
    /// timelock's own opaque `op_hash` commitment scheme.
    pub action_hash: BytesN<32>,
    pub created_at: u64,
    pub voting_deadline: u64,
    pub for_votes: i128,
    pub against_votes: i128,
    pub status: ProposalStatus,
    pub timelock_op_id: Option<u64>,
}

#[contracttype]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VoteRecord {
    pub support: bool,
    pub weight: i128,
}

#[contracttype]
pub enum DataKey {
    Admin,
    Timelock,
    ProposalCounter,
    VotingPeriod,
    QuorumBps,
    ApprovalBps,
    ExecutionDelay,
    TotalVotingPower,
    VotingPower(Address),
    Proposal(u64),
    Vote(u64, Address),
    // -- pausable --
    Paused,
    PauseSigner(Address),
    PauseSignerCount,
    PauseThreshold,
    PauseProposalCounter,
    PauseProposal(u64),
    PauseApprovalCount(u64),
    PauseApproval(u64, Address),
}

#[contract]
pub struct VinculumGovernance;

#[contractimpl]
impl VinculumGovernance {
    /// Initialize the governance contract.
    ///
    /// - `timelock_addr`: address of the `timelock` contract instance this
    ///   governance contract will queue approved proposals into. That
    ///   timelock instance's admin must be set to this governance
    ///   contract's own address (see module-level deployment note).
    /// - `voting_period`: seconds a proposal stays open for voting.
    /// - `quorum_bps` / `approval_bps`: basis points (0-10000), fixed for
    ///   the lifetime of this contract instance, mirroring the existing
    ///   bond-embedded slash-governance design.
    /// - `execution_delay`: seconds passed to the timelock on queue; must be
    ///   at least `timelock::min_delay_seconds()`.
    pub fn initialize(
        e: Env,
        admin: Address,
        timelock_addr: Address,
        voting_period: u64,
        quorum_bps: u32,
        approval_bps: u32,
        execution_delay: u64,
    ) {
        bump_instance_ttl(&e);
        if e.storage().instance().has(&DataKey::Admin) {
            panic_with_error!(&e, ContractError::AlreadyInitialized);
        }
        if quorum_bps > BPS_DENOMINATOR
            || approval_bps > BPS_DENOMINATOR
            || voting_period == 0
            || execution_delay < timelock::min_delay_seconds()
        {
            panic_with_error!(&e, ContractError::InvalidGovernanceConfig);
        }

        e.storage().instance().set(&DataKey::Admin, &admin);
        e.storage()
            .instance()
            .set(&DataKey::Timelock, &timelock_addr);
        e.storage()
            .instance()
            .set(&DataKey::VotingPeriod, &voting_period);
        e.storage().instance().set(&DataKey::QuorumBps, &quorum_bps);
        e.storage()
            .instance()
            .set(&DataKey::ApprovalBps, &approval_bps);
        e.storage()
            .instance()
            .set(&DataKey::ExecutionDelay, &execution_delay);
        e.storage()
            .instance()
            .set(&DataKey::ProposalCounter, &0_u64);
        e.storage()
            .instance()
            .set(&DataKey::TotalVotingPower, &0_i128);

        e.events()
            .publish((Symbol::new(&e, "governance_initialized"),), admin);
    }

    /// Admin-assigned voting power for `voter`. Intended to be kept in sync
    /// with bonded stake / tier by an off-chain indexer (see module docs).
    pub fn set_voting_power(e: Env, admin: Address, voter: Address, weight: i128) {
        bump_instance_ttl(&e);
        require_admin(&e, &admin);

        if weight < 0 {
            panic_with_error!(&e, ContractError::NegativeStake);
        }

        let key = DataKey::VotingPower(voter.clone());
        let old_weight: i128 = e.storage().persistent().get(&key).unwrap_or(0);

        let total: i128 = e
            .storage()
            .instance()
            .get(&DataKey::TotalVotingPower)
            .unwrap_or(0);
        let total = total
            .checked_sub(old_weight)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::Underflow));
        let total = total
            .checked_add(weight)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));
        e.storage()
            .instance()
            .set(&DataKey::TotalVotingPower, &total);

        e.storage().persistent().set(&key, &weight);

        e.events().publish(
            (Symbol::new(&e, "voting_power_set"), voter),
            weight,
        );
    }

    /// Create a new proposal. Requires the proposer to hold nonzero voting
    /// power. `action_hash` is a commitment to whatever off-chain-agreed
    /// action this proposal represents; this contract does not interpret
    /// it, only queues it into the timelock once approved.
    pub fn propose(e: Env, proposer: Address, title: String, action_hash: BytesN<32>) -> u64 {
        bump_instance_ttl(&e);
        pausable::require_not_paused(&e);
        proposer.require_auth();

        if Self::get_voting_power(e.clone(), proposer.clone()) <= 0 {
            panic_with_error!(&e, ContractError::ZeroVotingPower);
        }

        let id: u64 = e
            .storage()
            .instance()
            .get(&DataKey::ProposalCounter)
            .unwrap_or(0);
        let next_id = id
            .checked_add(1)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));
        e.storage()
            .instance()
            .set(&DataKey::ProposalCounter, &next_id);

        let voting_period: u64 = e
            .storage()
            .instance()
            .get(&DataKey::VotingPeriod)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::NotInitialized));
        let now = e.ledger().timestamp();
        let voting_deadline = now
            .checked_add(voting_period)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));

        let proposal = GovernanceProposal {
            id,
            proposer: proposer.clone(),
            title,
            action_hash: action_hash.clone(),
            created_at: now,
            voting_deadline,
            for_votes: 0,
            against_votes: 0,
            status: ProposalStatus::Pending,
            timelock_op_id: None,
        };
        e.storage().persistent().set(&DataKey::Proposal(id), &proposal);

        e.events().publish(
            (Symbol::new(&e, "proposal_created"), id),
            (proposer, action_hash, voting_deadline),
        );

        id
    }

    /// Cast a vote on a pending proposal. Weight is the voter's current
    /// assigned voting power at the time of the vote.
    pub fn vote(e: Env, voter: Address, proposal_id: u64, support: bool) {
        bump_instance_ttl(&e);
        pausable::require_not_paused(&e);
        voter.require_auth();

        let mut proposal = Self::get_proposal(e.clone(), proposal_id);
        if proposal.status != ProposalStatus::Pending {
            panic_with_error!(&e, ContractError::GovProposalFinalized);
        }
        if e.ledger().timestamp() > proposal.voting_deadline {
            panic_with_error!(&e, ContractError::VotingClosed);
        }

        let vote_key = DataKey::Vote(proposal_id, voter.clone());
        if e.storage().persistent().has(&vote_key) {
            panic_with_error!(&e, ContractError::AlreadyVoted);
        }

        let weight = Self::get_voting_power(e.clone(), voter.clone());
        if weight <= 0 {
            panic_with_error!(&e, ContractError::ZeroVotingPower);
        }

        if support {
            proposal.for_votes = proposal
                .for_votes
                .checked_add(weight)
                .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));
        } else {
            proposal.against_votes = proposal
                .against_votes
                .checked_add(weight)
                .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));
        }

        e.storage()
            .persistent()
            .set(&vote_key, &VoteRecord { support, weight });
        e.storage()
            .persistent()
            .set(&DataKey::Proposal(proposal_id), &proposal);

        e.events().publish(
            (Symbol::new(&e, "vote_cast"), proposal_id, voter),
            (support, weight),
        );
    }

    /// Finalize a proposal once its voting deadline has passed: checks
    /// quorum and approval thresholds and either queues the action into the
    /// timelock (`Approved`) or marks it `Rejected`. Callable by anyone.
    pub fn finalize(e: Env, proposal_id: u64) -> ProposalStatus {
        bump_instance_ttl(&e);
        pausable::require_not_paused(&e);

        let mut proposal = Self::get_proposal(e.clone(), proposal_id);
        if proposal.status != ProposalStatus::Pending {
            panic_with_error!(&e, ContractError::GovProposalFinalized);
        }
        if e.ledger().timestamp() <= proposal.voting_deadline {
            panic_with_error!(&e, ContractError::VotingNotEnded);
        }

        let total_cast = proposal
            .for_votes
            .checked_add(proposal.against_votes)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));
        let total_power: i128 = e
            .storage()
            .instance()
            .get(&DataKey::TotalVotingPower)
            .unwrap_or(0);
        let quorum_bps: u32 = e
            .storage()
            .instance()
            .get(&DataKey::QuorumBps)
            .unwrap_or(0);
        let approval_bps: u32 = e
            .storage()
            .instance()
            .get(&DataKey::ApprovalBps)
            .unwrap_or(0);

        let quorum_met = total_cast
            .checked_mul(BPS_DENOMINATOR as i128)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow))
            >= total_power
                .checked_mul(quorum_bps as i128)
                .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));

        let approval_met = quorum_met
            && proposal
                .for_votes
                .checked_mul(BPS_DENOMINATOR as i128)
                .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow))
                >= total_cast
                    .checked_mul(approval_bps as i128)
                    .unwrap_or_else(|| panic_with_error!(&e, ContractError::Overflow));

        if quorum_met && approval_met {
            let timelock_addr: Address = e
                .storage()
                .instance()
                .get(&DataKey::Timelock)
                .unwrap_or_else(|| panic_with_error!(&e, ContractError::NotInitialized));
            let execution_delay: u64 = e
                .storage()
                .instance()
                .get(&DataKey::ExecutionDelay)
                .unwrap_or_else(|| panic_with_error!(&e, ContractError::NotInitialized));

            let client = TimelockContractClient::new(&e, &timelock_addr);
            let op_id = client.queue_operation(
                &e.current_contract_address(),
                &proposal.action_hash,
                &execution_delay,
            );

            proposal.status = ProposalStatus::Approved;
            proposal.timelock_op_id = Some(op_id);
            e.events().publish(
                (Symbol::new(&e, "proposal_approved"), proposal_id),
                op_id,
            );
        } else {
            proposal.status = ProposalStatus::Rejected;
            e.events().publish(
                (Symbol::new(&e, "proposal_rejected"), proposal_id),
                (proposal.for_votes, proposal.against_votes),
            );
        }

        e.storage()
            .persistent()
            .set(&DataKey::Proposal(proposal_id), &proposal);

        proposal.status
    }

    /// Admin-only escape hatch to cancel a still-pending proposal (e.g. one
    /// found to reference a malformed or unsafe action). Intentionally not
    /// gated on the pause flag, so a bad proposal can still be cancelled
    /// while the contract is paused.
    pub fn cancel(e: Env, admin: Address, proposal_id: u64) {
        bump_instance_ttl(&e);
        require_admin(&e, &admin);

        let mut proposal = Self::get_proposal(e.clone(), proposal_id);
        if proposal.status != ProposalStatus::Pending {
            panic_with_error!(&e, ContractError::GovProposalFinalized);
        }
        proposal.status = ProposalStatus::Cancelled;
        e.storage()
            .persistent()
            .set(&DataKey::Proposal(proposal_id), &proposal);

        e.events()
            .publish((Symbol::new(&e, "proposal_cancelled"), proposal_id), proposal.proposer);
    }

    /// Record that an approved proposal's timelocked operation has been
    /// executed, once the timelock confirms it. Purely a bookkeeping
    /// convenience for indexers/UIs; does not itself perform the action.
    pub fn mark_executed(e: Env, proposal_id: u64) {
        bump_instance_ttl(&e);

        let mut proposal = Self::get_proposal(e.clone(), proposal_id);
        if proposal.status == ProposalStatus::Executed {
            return;
        }
        if proposal.status != ProposalStatus::Approved {
            panic_with_error!(&e, ContractError::GovProposalNotApproved);
        }

        let timelock_addr: Address = e
            .storage()
            .instance()
            .get(&DataKey::Timelock)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::NotInitialized));
        let client = TimelockContractClient::new(&e, &timelock_addr);
        if !client.is_operation_executed(&proposal.action_hash) {
            panic_with_error!(&e, ContractError::TimelockNotReady);
        }

        proposal.status = ProposalStatus::Executed;
        e.storage()
            .persistent()
            .set(&DataKey::Proposal(proposal_id), &proposal);

        e.events()
            .publish((Symbol::new(&e, "proposal_marked_executed"), proposal_id), proposal.action_hash);
    }

    // --- Views ---

    pub fn get_proposal(e: Env, proposal_id: u64) -> GovernanceProposal {
        e.storage()
            .persistent()
            .get(&DataKey::Proposal(proposal_id))
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::GovProposalNotFound))
    }

    pub fn get_vote(e: Env, proposal_id: u64, voter: Address) -> Option<VoteRecord> {
        e.storage()
            .persistent()
            .get(&DataKey::Vote(proposal_id, voter))
    }

    pub fn get_voting_power(e: Env, voter: Address) -> i128 {
        e.storage()
            .persistent()
            .get(&DataKey::VotingPower(voter))
            .unwrap_or(0)
    }

    pub fn get_total_voting_power(e: Env) -> i128 {
        e.storage()
            .instance()
            .get(&DataKey::TotalVotingPower)
            .unwrap_or(0)
    }

    pub fn get_quorum_config(e: Env) -> (u32, u32) {
        let quorum_bps: u32 = e.storage().instance().get(&DataKey::QuorumBps).unwrap_or(0);
        let approval_bps: u32 = e
            .storage()
            .instance()
            .get(&DataKey::ApprovalBps)
            .unwrap_or(0);
        (quorum_bps, approval_bps)
    }

    pub fn get_voting_period(e: Env) -> u64 {
        e.storage()
            .instance()
            .get(&DataKey::VotingPeriod)
            .unwrap_or(0)
    }

    pub fn get_execution_delay(e: Env) -> u64 {
        e.storage()
            .instance()
            .get(&DataKey::ExecutionDelay)
            .unwrap_or(0)
    }

    pub fn get_admin(e: Env) -> Address {
        e.storage()
            .instance()
            .get(&DataKey::Admin)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::NotInitialized))
    }

    pub fn get_timelock(e: Env) -> Address {
        e.storage()
            .instance()
            .get(&DataKey::Timelock)
            .unwrap_or_else(|| panic_with_error!(&e, ContractError::NotInitialized))
    }

    // --- Pause (mirrors the multi-sig pause pattern used across every
    // Vinculum contract; see `pausable` module) ---

    pub fn is_paused(e: Env) -> bool {
        pausable::is_paused(&e)
    }

    pub fn pause(e: Env, caller: Address) -> Option<u64> {
        bump_instance_ttl(&e);
        pausable::pause(&e, &caller)
    }

    pub fn unpause(e: Env, caller: Address) -> Option<u64> {
        bump_instance_ttl(&e);
        pausable::unpause(&e, &caller)
    }

    pub fn set_pause_signer(e: Env, admin: Address, signer: Address, enabled: bool) {
        bump_instance_ttl(&e);
        pausable::set_pause_signer(&e, &admin, &signer, enabled);
    }

    pub fn set_pause_threshold(e: Env, admin: Address, threshold: u32) {
        bump_instance_ttl(&e);
        pausable::set_pause_threshold(&e, &admin, threshold);
    }

    pub fn approve_pause_proposal(e: Env, signer: Address, proposal_id: u64) {
        bump_instance_ttl(&e);
        pausable::approve_pause_proposal(&e, &signer, proposal_id);
    }

    pub fn execute_pause_proposal(e: Env, proposal_id: u64) {
        bump_instance_ttl(&e);
        pausable::execute_pause_proposal(&e, proposal_id);
    }
}

#[cfg(test)]
mod test {
    use super::*;
    use soroban_sdk::testutils::{Address as _, Ledger};

    fn setup() -> (Env, VinculumGovernanceClient<'static>, Address, Address) {
        let env = Env::default();
        env.mock_all_auths();

        let admin = Address::generate(&env);
        let gov_id = env.register(VinculumGovernance, ());
        let timelock_id = env.register(timelock::TimelockContract, ());

        let gov_client = VinculumGovernanceClient::new(&env, &gov_id);
        let timelock_client = TimelockContractClient::new(&env, &timelock_id);

        // The timelock's admin must be the governance contract itself so it
        // can queue approved proposals (see module-level deployment note).
        timelock_client.initialize(&gov_id);

        gov_client.initialize(
            &admin,
            &timelock_id,
            &1_000_u64,       // voting_period
            &5_000_u32,       // quorum_bps (50%)
            &5_000_u32,       // approval_bps (50%)
            &timelock::min_delay_seconds(),
        );

        (env, gov_client, admin, timelock_id)
    }

    fn hash(env: &Env, byte: u8) -> BytesN<32> {
        BytesN::from_array(env, &[byte; 32])
    }

    #[test]
    fn initialize_rejects_double_init() {
        let (env, client, admin, timelock_id) = setup();
        let err = client
            .try_initialize(
                &admin,
                &timelock_id,
                &1_000_u64,
                &5_000_u32,
                &5_000_u32,
                &timelock::min_delay_seconds(),
            )
            .unwrap_err()
            .unwrap();
        assert_eq!(err, ContractError::AlreadyInitialized);
    }

    #[test]
    fn set_voting_power_updates_total() {
        let (env, client, admin, _timelock_id) = setup();
        let voter = Address::generate(&env);

        client.set_voting_power(&admin, &voter, &100);
        assert_eq!(client.get_voting_power(&voter), 100);
        assert_eq!(client.get_total_voting_power(), 100);

        // Updating replaces, not adds.
        client.set_voting_power(&admin, &voter, &40);
        assert_eq!(client.get_voting_power(&voter), 40);
        assert_eq!(client.get_total_voting_power(), 40);
    }

    #[test]
    fn propose_requires_voting_power() {
        let (env, client, _admin, _timelock_id) = setup();
        let proposer = Address::generate(&env);
        let title = String::from_str(&env, "no power");

        let err = client
            .try_propose(&proposer, &title, &hash(&env, 1))
            .unwrap_err()
            .unwrap();
        assert_eq!(err, ContractError::ZeroVotingPower);
    }

    #[test]
    fn vote_rejects_double_vote() {
        let (env, client, admin, _timelock_id) = setup();
        let proposer = Address::generate(&env);
        let voter = Address::generate(&env);
        client.set_voting_power(&admin, &proposer, &100);
        client.set_voting_power(&admin, &voter, &100);

        let title = String::from_str(&env, "proposal");
        let id = client.propose(&proposer, &title, &hash(&env, 2));

        client.vote(&voter, &id, &true);
        let err = client.try_vote(&voter, &id, &true).unwrap_err().unwrap();
        assert_eq!(err, ContractError::AlreadyVoted);
    }

    #[test]
    fn finalize_rejects_before_deadline() {
        let (env, client, admin, _timelock_id) = setup();
        let proposer = Address::generate(&env);
        client.set_voting_power(&admin, &proposer, &100);
        let title = String::from_str(&env, "proposal");
        let id = client.propose(&proposer, &title, &hash(&env, 3));

        let err = client.try_finalize(&id).unwrap_err().unwrap();
        assert_eq!(err, ContractError::VotingNotEnded);
    }

    #[test]
    fn finalize_approves_and_queues_into_timelock() {
        let (env, client, admin, timelock_id) = setup();
        let proposer = Address::generate(&env);
        client.set_voting_power(&admin, &proposer, &100);

        let title = String::from_str(&env, "raise fee cap");
        let action_hash = hash(&env, 4);
        let id = client.propose(&proposer, &title, &action_hash);
        client.vote(&proposer, &id, &true);

        let deadline = client.get_proposal(&id).voting_deadline;
        env.ledger().with_mut(|li| li.timestamp = deadline + 1);

        let status = client.finalize(&id);
        assert_eq!(status, ProposalStatus::Approved);

        let proposal = client.get_proposal(&id);
        assert!(proposal.timelock_op_id.is_some());

        // Fast-forward past the timelock delay and confirm mark_executed
        // reflects the timelock's own execution state.
        let timelock_client = TimelockContractClient::new(&env, &timelock_id);
        let op = timelock_client
            .get_operation(&proposal.timelock_op_id.unwrap())
            .unwrap();
        env.ledger().with_mut(|li| li.timestamp = op.eta);
        timelock_client.execute_operation(&proposal.timelock_op_id.unwrap());

        client.mark_executed(&id);
        assert_eq!(client.get_proposal(&id).status, ProposalStatus::Executed);
    }

    #[test]
    fn finalize_rejects_when_quorum_not_met() {
        let (env, client, admin, _timelock_id) = setup();
        let proposer = Address::generate(&env);
        let other = Address::generate(&env);
        // proposer has 10% of total voting power -> below the 50% quorum.
        client.set_voting_power(&admin, &proposer, &10);
        client.set_voting_power(&admin, &other, &90);

        let title = String::from_str(&env, "proposal");
        let id = client.propose(&proposer, &title, &hash(&env, 5));
        client.vote(&proposer, &id, &true);

        let deadline = client.get_proposal(&id).voting_deadline;
        env.ledger().with_mut(|li| li.timestamp = deadline + 1);

        let status = client.finalize(&id);
        assert_eq!(status, ProposalStatus::Rejected);
    }

    #[test]
    fn cancel_marks_cancelled() {
        let (env, client, admin, _timelock_id) = setup();
        let proposer = Address::generate(&env);
        client.set_voting_power(&admin, &proposer, &100);
        let title = String::from_str(&env, "proposal");
        let id = client.propose(&proposer, &title, &hash(&env, 6));

        client.cancel(&admin, &id);
        assert_eq!(client.get_proposal(&id).status, ProposalStatus::Cancelled);

        let err = client.try_vote(&proposer, &id, &true).unwrap_err().unwrap();
        assert_eq!(err, ContractError::GovProposalFinalized);
    }

    #[test]
    fn pause_blocks_propose() {
        let (env, client, admin, _timelock_id) = setup();
        client.pause(&admin);
        let proposer = Address::generate(&env);
        client.set_voting_power(&admin, &proposer, &100);
        let title = String::from_str(&env, "proposal");

        let err = client
            .try_propose(&proposer, &title, &hash(&env, 7))
            .unwrap_err()
            .unwrap();
        assert_eq!(err, ContractError::ContractPaused);
    }
}
