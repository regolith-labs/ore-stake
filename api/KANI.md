# Kani proofs for `ore-stake-api`

Formal verification harnesses for pure state transitions in `Vesting` and `Stake`.
They compile only under `cfg(kani)` and do not affect normal, SBF, or `cargo test` builds.

## Install

```bash
cargo install --locked kani-verifier
cargo kani setup
```

Requires network access the first time (`cargo kani setup` downloads the Kani bundle).

## Run

From the workspace root:

```bash
cargo kani -p ore-stake-api
```

Harnesses live in `api/src/kani_proofs.rs`.

## Domain constants

| Symbol | Value | Meaning |
|---|---|---|
| `MAX_SUPPLY` | `3_000_000 * 10^11` | ORE mint cap (`ore-mint-api`); referenced only as an upper ceiling for `VEST_AMOUNT_MAX` |
| `VEST_AMOUNT_MAX` | `10^15` (~10k ORE) | Bound for pure `u64`/`u128` schedule math and for `proof_distribute_fresh_schedule` (which also takes one `Numeric::from_fraction` vest). Subset of `MAX_SUPPLY`; the bound actually assumed |
| `NUMERIC_AMOUNT_MAX` | `256` | Solver-friendly subset for most `Numeric` / I80F48 paths (stake ops, rewards mono, restart amounts). Vest calls `from_fraction` whenever `total_staked > 0`, even for a 0 delta. (Fresh-schedule uses `VEST_AMOUNT_MAX` instead.) |
| `SOLVENCY_AMOUNT_MAX` | `64` | Two-staker solvency domain (SAT/CBMC solver limit; property scales because fixed-point div/mul truncate and `to_u64` floors) |
| `ONE_HOUR` | `3600` | Vesting period (seconds) |
| `MIN_DISTRIBUTE_AMOUNT` | `ONE_ORE / 1000` (`100_000_000`) | Smallest Distribute that restarts an active vesting window |

## Harnesses

### Vesting

| Harness | Property | `kani::assume` domain |
|---|---|---|
| `proof_vest_conservation` | After successful `vest`: `vested <= initial`; delta `<= initial - old_vested`; `vested == old + delta` | well-formed (`vested <= initial <= VEST_AMOUNT_MAX`); schedule-consistent at `now`; `start <= now <= start + 2*ONE_HOUR`; `total_staked == 0` |
| `proof_vest_rewards_factor_mono` | `rewards_factor` non-decreasing when `total_staked > 0` | `vested == 0`; `initial, prior, total_staked` in `0..=NUMERIC_AMOUNT_MAX` with `total_staked >= 1`; prior factor `from_fraction(prior, total_staked)`; `0 <= now <= ONE_HOUR` |
| `proof_vest_before_start_zero` | `now < start_time` ⇒ delta `0`, vesting unchanged | well-formed (`<= VEST_AMOUNT_MAX`); `0 <= now < start_time <= i64::MAX/2` |
| `proof_vest_at_start_unvested_zero` | `now == start_time` and `vested == 0` ⇒ delta `0` | `initial <= VEST_AMOUNT_MAX`; `0 <= start <= i64::MAX/2` |
| `proof_vest_idempotent_same_timestamp` | Second `vest` at the same `now` returns `0` | well-formed + consistent (`<= VEST_AMOUNT_MAX`); starts `vested == 0`; `total_staked == 0` |
| `proof_distribute_no_deposits_unchanged` | `total_staked == 0` ⇒ `Err(NoDeposits)` and vesting/treasury (incl. `rewards_factor`) unchanged | unrestricted vesting + amount; factor via `from_u64` in `0..=NUMERIC_AMOUNT_MAX` |
| `proof_distribute_fresh_schedule` | After inner vest completes the hour ⇒ `start_time = now`, `initial = amount`, `vested = 0` | `vested <= initial <= VEST_AMOUNT_MAX`; `ONE_HOUR <= now <= i64::MAX / 2`; `amount, total_staked <= VEST_AMOUNT_MAX`; `total_staked > 0` |
| `proof_distribute_restart_invariants` | Active distribute of at least `MIN_DISTRIBUTE_AMOUNT` credits `rewards_factor` with exactly `due - vested`, then `paid + initial' == initial - vested + amount`, `vested = 0`, `start_time = now`; schedule pays `0` at `now` and `initial'` at `now + ONE_HOUR` | fixed mid-point `elapsed = ONE_HOUR/2`; symbolic `vested <= due`; `initial`/`total_staked` within `NUMERIC_AMOUNT_MAX`; `amount >= MIN_DISTRIBUTE_AMOUNT` |
| `proof_distribute_dust_keeps_window` | Active dust (`amount < MIN_DISTRIBUTE_AMOUNT`) credits `rewards_factor` with exactly `due - vested`, then `initial' = initial + amount`, `vested = due`, `start_time` unchanged; schedule pays `initial'` at the original end | fixed mid-point `elapsed = ONE_HOUR/2`; symbolic `vested <= due < initial`; `amount < MIN_DISTRIBUTE_AMOUNT`; `initial`/`total_staked` within `NUMERIC_AMOUNT_MAX` |

### Stake

| Harness | Property | `kani::assume` domain |
|---|---|---|
| `proof_update_rewards_numeric_accrual` | Rewards non-decreasing; `rewards <= dist`; factor synced; idempotent | `1 <= total_staked <= NUMERIC_AMOUNT_MAX`; `balance <= total_staked`; `dist <= NUMERIC_AMOUNT_MAX`; zero factors / complete vesting |
| `proof_deposit_updates_balances` | Deposit adds the same `actual = min(amount, sender)` to stake and treasury; `balance <= total_staked` | synced factors; complete vesting; balances/`actual` within `NUMERIC_AMOUNT_MAX` |
| `proof_withdraw_updates_balances` | Withdraw subtracts the same `actual`; no underflow; `balance <= total_staked` | `balance <= total_staked <= NUMERIC_AMOUNT_MAX`; synced factors |
| `proof_claim_decreases_rewards` | Claim subtracts exact `min(amount, rewards)` | synced factors; complete vesting; `rewards <= NUMERIC_AMOUNT_MAX` |
| `proof_two_staker_solvency_no_over_distribution` | After full-hour vest of `amount`, `claimed_a + claimed_b <= amount` | fresh schedule of `amount`; `bal_a + bal_b == total_staked <= SOLVENCY_AMOUNT_MAX` (64); claim at `ONE_HOUR` |

## Edge cases (documented, not weakened away)

- **Broken vesting schedule:** if `schedule_vested_at(now) < vested_amount`, `vest` returns `Err(Overflow)` and leaves state unchanged. Harnesses that unwrap `vest` assume schedule consistency (or `vested == 0`) so that path is out of scope for the Ok-path properties.
- **`now == start_time` with `vested_amount > 0`:** production early-returns only for `now < start_time`. Equality falls into the linear product (0) and then `checked_sub`, which would error — but that state is unreachable under normal schedule construction: every distribute starts the schedule at `now` with `vested = 0`.
- **Dust Distribute:** an amount below `MIN_DISTRIBUTE_AMOUNT` (`ONE_ORE / 1000`) does not restart an active window. The dust is added to the current total and finishes at the original end, so repeated dust pings cannot defer the hour. A dust amount with no active schedule starts a fresh hour, because there is nothing left to defer.

## Notes

- The two-staker solvency `<= 64` bound is a SAT/CBMC solver limit; the property scales because fixed-point div/mul truncate and `Numeric::to_u64` floors (no rounding up).
- If a harness fails, treat it as a real counterexample candidate: do not weaken assumes to hide it—document the failing inputs in the PR.
