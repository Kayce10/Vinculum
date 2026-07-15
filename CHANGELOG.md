# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

### Added

- **Protocol Governance Contract**: New `vinculum_governance` contract — protocol-wide, stake-weighted proposal creation and voting, queued into the existing `timelock` contract for delayed execution (the first real consumer of that contract in the workspace). Voting power is admin-assigned, meant to be kept in sync with bonded stake/tier by the same off-chain process that already indexes `tier_changed` events. See `docs/protocol-governance.md`.

### Changed

- **Project rename**: Renamed the workspace and all `credence_*`-prefixed crates from `Credence` to `Vinculum` (e.g. `credence_bond` → `vinculum_bond`, `credence_errors` → `vinculum_errors`). Contract behavior is unchanged; this is a naming/branding update across crate names, package names, and documentation.

### Fixed

- Tighten storage TTL bumps across all contracts to prevent silent archival of hot-path data (closes #570). Adds `bump_instance_ttl` to every public entrypoint in `vinculum_registry`, `admin`, `vinculum_treasury`, `arbitration`, `vinculum_multisig`, `timelock`, and `vinculum_delegation`; adds `extend_ttl` after every persistent write (and on reads) in `vinculum_bond` slash history, emergency audit trail, and claims modules.

### Added

- **Timelock Timeout Test**: Added explicit timeout regression coverage for time-locked operation execution after the grace period (`timelock`).
- **Pause Signer Invariant**: Added invariant test for PauseSignerCount to prevent drift (`vinculum_delegation`).
- **Slash Bond Core**: Implemented admin-only `slash_bond` functionality with partial/full slashing and event emission.
- **Treasury Guardrails**: Added comprehensive tests and functionality for liquidity floor and slippage protection mechanisms in treasury withdrawals (`vinculum_treasury`).
- **Batch Bond Atomicity**: Enhanced batch operations with explicit empty batch handling and `MAX_BATCH_BOND_SIZE` enforcement (`vinculum_bond`).

### Changed

- **SafeERC20 Migration**: Replaced direct `TokenClient` calls with safe wrapper functions to support non-compliant ERC20 tokens across the protocol.
- **Protocol Fixes**: Resolved compilation errors, completed `top_up` and `extend_duration` with overflow protection.
- **Event Indexing**: Migrated lifecycle events to V2 for optimized off-chain indexing.
