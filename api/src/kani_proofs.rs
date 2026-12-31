//! Kani proof harnesses for ore-stake-api pure state transitions.
//!
//! Compiled only under `cfg(kani)` (`cargo kani -p ore-stake-api`). See `api/KANI.md`.

use crate::consts::{MIN_DISTRIBUTE_AMOUNT, ONE_HOUR};
use crate::error::OreStakeError;
use crate::state::{Stake, Treasury, Vesting};
use ore_mint_api::consts::MAX_SUPPLY;
use solana_program::clock::Clock;
use solana_program::program_option::COption;
use solana_program::pubkey::Pubkey;
use spl_token::state::{Account as SplTokenAccount, AccountState};
use steel::*;

/// Solver-friendly upper bound for most paths that flow through `Numeric` / I80F48
/// (stake deposit/withdraw/claim, rewards mono, restart amounts, etc.).
/// Note: `Vesting::vest` calls `Numeric::from_fraction` whenever `total_staked > 0`,
/// even if the vested delta is 0 — so deposit-bearing vest/distribute paths pay
/// this I80F48 cost. Keep small so CBMC finishes cleanly.
/// (`proof_distribute_fresh_schedule` instead uses the larger `VEST_AMOUNT_MAX`
/// for its single `from_fraction` vest.)
const NUMERIC_AMOUNT_MAX: u64 = 256;

/// Even tighter bound for the two-staker solvency harness (full vest + two claims).
const SOLVENCY_AMOUNT_MAX: u64 = 64;

/// Bound for pure `u64`/`u128` vesting schedule math, and for
/// `proof_distribute_fresh_schedule` (which also takes one `Numeric::from_fraction`
/// vest when `total_staked > 0`). Matches the largest amount in unit tests
/// (~10k ORE); subset of `MAX_SUPPLY`.
const VEST_AMOUNT_MAX: u64 = 1_000_000_000_000_000;
const _: () = assert!(VEST_AMOUNT_MAX <= MAX_SUPPLY);

fn clock(ts: i64) -> Clock {
    Clock {
        slot: 0,
        epoch_start_timestamp: 0,
        epoch: 0,
        leader_schedule_epoch: 0,
        unix_timestamp: ts,
    }
}

fn treasury(total_staked: u64) -> Treasury {
    Treasury {
        rewards_factor: Numeric::ZERO,
        total_staked,
    }
}

fn vesting(initial_amount: u64, vested_amount: u64, start_time: i64) -> Vesting {
    Vesting {
        initial_amount,
        vested_amount,
        start_time,
    }
}

fn stake(balance: u64) -> Stake {
    Stake {
        authority: Pubkey::default(),
        balance,
        compound_fee: 0,
        compound_fee_reserve: 0,
        last_claim_at: 0,
        last_deposit_at: 0,
        last_withdraw_at: 0,
        rewards_factor: Numeric::ZERO,
        rewards: 0,
        lifetime_rewards: 0,
    }
}

fn token_sender(amount: u64) -> TokenAccount {
    TokenAccount::V0(SplTokenAccount {
        mint: Pubkey::default(),
        owner: Pubkey::default(),
        amount,
        delegate: COption::None,
        state: AccountState::Initialized,
        is_native: COption::None,
        delegated_amount: 0,
        close_authority: COption::None,
    })
}

/// Mirror of `Vesting::vest` schedule math (without treasury side effects).
fn schedule_vested_at(v: &Vesting, now: i64) -> u64 {
    if now < v.start_time {
        return 0;
    }
    let time_elapsed = now - v.start_time;
    if time_elapsed >= ONE_HOUR {
        v.initial_amount
    } else {
        ((v.initial_amount as u128 * time_elapsed as u128) / ONE_HOUR as u128) as u64
    }
}

fn assume_well_formed_vesting(v: &Vesting, amount_max: u64) {
    kani::assume(v.vested_amount <= v.initial_amount);
    kani::assume(v.initial_amount <= amount_max);
    kani::assume(v.start_time >= 0);
}

fn assume_consistent_at(v: &Vesting, now: i64) {
    kani::assume(now >= v.start_time);
    kani::assume(now <= v.start_time.saturating_add(2 * ONE_HOUR));
    kani::assume(schedule_vested_at(v, now) >= v.vested_amount);
}

// ---------------------------------------------------------------------------
// Vesting::vest
// ---------------------------------------------------------------------------

/// Conservation of vested amounts for a consistent, well-formed schedule
/// (`total_staked == 0` so this path stays on `u64`/`u128` math only).
///
/// Assumes:
/// - `vested_amount <= initial_amount <= VEST_AMOUNT_MAX` (`10^15`)
/// - `start_time <= now <= start_time + 2 * ONE_HOUR`
/// - schedule consistency: `schedule_vested_at(now) >= vested_amount`
///   (otherwise `vest` returns `Err(Overflow)` by design — see unit test
///   `test_vest_checked_sub_rejects_broken_schedule`)
/// - `total_staked == 0`
#[kani::proof]
fn proof_vest_conservation() {
    let initial_amount: u64 = kani::any();
    let vested_amount: u64 = kani::any();
    let start_time: i64 = kani::any();
    let now: i64 = kani::any();

    let mut v = vesting(initial_amount, vested_amount, start_time);
    assume_well_formed_vesting(&v, VEST_AMOUNT_MAX);
    assume_consistent_at(&v, now);

    let mut t = treasury(0);
    let old_vested = v.vested_amount;

    let delta = v.vest(&clock(now), &mut t).unwrap();

    assert!(v.vested_amount <= v.initial_amount);
    assert!(delta <= v.initial_amount - old_vested);
    assert!(v.vested_amount == old_vested + delta);
}

/// `rewards_factor` is monotonically non-decreasing when `total_staked > 0`.
///
/// Assumes: `vested == 0`, `initial <= NUMERIC_AMOUNT_MAX`,
/// `0 <= now <= ONE_HOUR`, `1 <= total_staked <= NUMERIC_AMOUNT_MAX`,
/// and a symbolic prior factor `from_fraction(prior, total_staked)` with
/// `prior <= NUMERIC_AMOUNT_MAX`.
#[kani::proof]
fn proof_vest_rewards_factor_mono() {
    let initial_amount: u64 = kani::any();
    let total_staked: u64 = kani::any();
    let prior: u64 = kani::any();
    let now: i64 = kani::any();

    kani::assume(initial_amount <= NUMERIC_AMOUNT_MAX);
    kani::assume(total_staked > 0);
    kani::assume(total_staked <= NUMERIC_AMOUNT_MAX);
    kani::assume(prior <= NUMERIC_AMOUNT_MAX);
    kani::assume(now >= 0);
    kani::assume(now <= ONE_HOUR);

    let mut v = vesting(initial_amount, 0, 0);
    let mut t = treasury(total_staked);
    t.rewards_factor = Numeric::from_fraction(prior, total_staked);
    let old_factor = t.rewards_factor;

    let _ = v.vest(&clock(now), &mut t).unwrap();
    assert!(t.rewards_factor >= old_factor);
}

/// `now < start_time` vests nothing and leaves vesting fields unchanged.
///
/// Note: production uses a strict `<` check. At `now == start_time` the linear
/// product is 0, so `vest` returns `Ok(0)` only when `vested_amount == 0`;
/// otherwise it returns `Err(Overflow)` (broken schedule). See
/// `proof_vest_at_start_unvested_zero`.
///
/// Assumes: well-formed vesting (`initial <= VEST_AMOUNT_MAX`);
/// `0 <= now < start_time <= i64::MAX/2`.
#[kani::proof]
fn proof_vest_before_start_zero() {
    let initial_amount: u64 = kani::any();
    let vested_amount: u64 = kani::any();
    let start_time: i64 = kani::any();
    let now: i64 = kani::any();

    let mut v = vesting(initial_amount, vested_amount, start_time);
    assume_well_formed_vesting(&v, VEST_AMOUNT_MAX);
    kani::assume(start_time <= i64::MAX / 2);
    kani::assume(start_time > 0);
    kani::assume(now >= 0);
    kani::assume(now < start_time);

    let old_initial = v.initial_amount;
    let old_vested = v.vested_amount;
    let old_start = v.start_time;
    let mut t = treasury(0);

    let delta = v.vest(&clock(now), &mut t).unwrap();
    assert!(delta == 0);
    assert!(v.initial_amount == old_initial);
    assert!(v.vested_amount == old_vested);
    assert!(v.start_time == old_start);
}

/// At `now == start_time` with `vested_amount == 0`, vest pays 0.
///
/// Assumes: `initial_amount <= VEST_AMOUNT_MAX`; `0 <= start_time <= i64::MAX/2`.
#[kani::proof]
fn proof_vest_at_start_unvested_zero() {
    let initial_amount: u64 = kani::any();
    let start_time: i64 = kani::any();

    kani::assume(initial_amount <= VEST_AMOUNT_MAX);
    kani::assume(start_time >= 0);
    kani::assume(start_time <= i64::MAX / 2);

    let mut v = vesting(initial_amount, 0, start_time);
    let mut t = treasury(0);

    let delta = v.vest(&clock(start_time), &mut t).unwrap();
    assert!(delta == 0);
    assert!(v.vested_amount == 0);
}

/// Calling `vest` twice at the same timestamp: second call returns 0.
///
/// Assumes: well-formed + consistent; `total_staked == 0`; starts from
/// `vested_amount == 0` so the first call cannot hit `Overflow`.
#[kani::proof]
fn proof_vest_idempotent_same_timestamp() {
    let initial_amount: u64 = kani::any();
    let start_time: i64 = kani::any();
    let now: i64 = kani::any();

    let mut v = vesting(initial_amount, 0, start_time);
    assume_well_formed_vesting(&v, VEST_AMOUNT_MAX);
    assume_consistent_at(&v, now);

    let mut t = treasury(0);
    let _ = v.vest(&clock(now), &mut t).unwrap();
    let vested_after = v.vested_amount;

    let delta2 = v.vest(&clock(now), &mut t).unwrap();
    assert!(delta2 == 0);
    assert!(v.vested_amount == vested_after);
}

// ---------------------------------------------------------------------------
// Vesting::distribute
// ---------------------------------------------------------------------------

/// `total_staked == 0` => `Err(NoDeposits)` and vesting/treasury unchanged.
///
/// Assumes: arbitrary vesting fields and distribute `amount`; treasury factor
/// is a `Numeric::from_u64` value in `0..=NUMERIC_AMOUNT_MAX`.
#[kani::proof]
fn proof_distribute_no_deposits_unchanged() {
    let mut v = vesting(kani::any(), kani::any(), kani::any());
    let amount: u64 = kani::any();
    let now: i64 = kani::any();
    let factor_bits: u64 = kani::any();
    kani::assume(factor_bits <= NUMERIC_AMOUNT_MAX);

    let mut t = treasury(0);
    t.rewards_factor = Numeric::from_u64(factor_bits);

    let old_initial = v.initial_amount;
    let old_vested = v.vested_amount;
    let old_start = v.start_time;
    let old_staked = t.total_staked;
    let old_factor = t.rewards_factor;

    let err = v.distribute(amount, &clock(now), &mut t).unwrap_err();
    assert!(err == OreStakeError::NoDeposits.into());
    assert!(v.initial_amount == old_initial);
    assert!(v.vested_amount == old_vested);
    assert!(v.start_time == old_start);
    assert!(t.total_staked == old_staked);
    assert!(t.rewards_factor == old_factor);
}

/// Fresh schedule when prior schedule is complete after the inner vest.
///
/// Covers both already-complete schedules and expired schedules that still had
/// unvested remainder (inner `vest` pays the remainder, then the new amount
/// starts a fresh hour).
///
/// Assumes:
/// - `vested_amount <= initial_amount <= VEST_AMOUNT_MAX`
/// - `start_time == 0` and `ONE_HOUR <= now <= i64::MAX / 2` so the inner
///   `vest` completes the hour (pays any remainder, then `vested >= initial`)
/// - `1 <= total_staked <= VEST_AMOUNT_MAX`, `amount <= VEST_AMOUNT_MAX`
#[kani::proof]
fn proof_distribute_fresh_schedule() {
    let initial_amount: u64 = kani::any();
    let vested_amount: u64 = kani::any();
    let amount: u64 = kani::any();
    let now: i64 = kani::any();
    let total_staked: u64 = kani::any();

    kani::assume(initial_amount <= VEST_AMOUNT_MAX);
    kani::assume(vested_amount <= initial_amount);
    kani::assume(amount <= VEST_AMOUNT_MAX);
    kani::assume(total_staked > 0);
    kani::assume(total_staked <= VEST_AMOUNT_MAX);
    kani::assume(now >= ONE_HOUR);
    kani::assume(now <= i64::MAX / 2);

    let mut v = vesting(initial_amount, vested_amount, 0);
    let mut t = treasury(total_staked);

    v.distribute(amount, &clock(now), &mut t).unwrap();

    assert!(v.start_time == now);
    assert!(v.initial_amount == amount);
    assert!(v.vested_amount == 0);
}

/// Distributing at least `MIN_DISTRIBUTE_AMOUNT` into an active mid-schedule
/// pays what is due at `now`, then restarts the unvested remainder plus the
/// new amount over a fresh hour.
///
/// Uses a fixed mid-point `elapsed = ONE_HOUR / 2` so CBMC is not asked to
/// quantify over every second in the hour (still symbolic in amounts).
///
/// Assumes:
/// - `start_time == ONE_HOUR`, `now == start + ONE_HOUR/2`
/// - `vested <= floor(initial / 2)`, `initial <= NUMERIC_AMOUNT_MAX`
/// - `amount >= MIN_DISTRIBUTE_AMOUNT`, `amount <= MIN_DISTRIBUTE_AMOUNT + NUMERIC_AMOUNT_MAX`
/// - `1 <= total_staked <= NUMERIC_AMOUNT_MAX`
#[kani::proof]
fn proof_distribute_restart_invariants() {
    let initial_amount: u64 = kani::any();
    let vested_amount: u64 = kani::any();
    let amount: u64 = kani::any();
    let total_staked: u64 = kani::any();

    kani::assume(initial_amount <= NUMERIC_AMOUNT_MAX);
    kani::assume(amount >= MIN_DISTRIBUTE_AMOUNT);
    kani::assume(amount <= MIN_DISTRIBUTE_AMOUNT + NUMERIC_AMOUNT_MAX);
    kani::assume(total_staked > 0);
    kani::assume(total_staked <= NUMERIC_AMOUNT_MAX);

    let elapsed: i64 = ONE_HOUR / 2;
    let start_time: i64 = ONE_HOUR;
    let now = start_time + elapsed;
    let due = ((initial_amount as u128 * elapsed as u128) / ONE_HOUR as u128) as u64;
    kani::assume(vested_amount <= due);

    let mut v = vesting(initial_amount, vested_amount, start_time);
    let mut t = treasury(total_staked);

    v.distribute(amount, &clock(now), &mut t).unwrap();

    let paid = due - vested_amount;
    assert!(t.rewards_factor == Numeric::from_fraction(paid, total_staked));
    assert!(paid + v.initial_amount == initial_amount - vested_amount + amount);
    assert!(v.vested_amount == 0);
    assert!(v.start_time == now);
    assert!(schedule_vested_at(&v, now) == 0);
    assert!(schedule_vested_at(&v, now + ONE_HOUR) == v.initial_amount);
}

/// Dust below `MIN_DISTRIBUTE_AMOUNT` on an active schedule pays what is due,
/// adds the dust to the vesting total, and leaves start and end unchanged.
///
/// Assumes:
/// - `start_time == ONE_HOUR`, `now == start + ONE_HOUR/2`
/// - `vested <= floor(initial / 2)`, `1 <= initial <= NUMERIC_AMOUNT_MAX`
/// - `amount < MIN_DISTRIBUTE_AMOUNT`
/// - `1 <= total_staked <= NUMERIC_AMOUNT_MAX`
#[kani::proof]
fn proof_distribute_dust_keeps_window() {
    let initial_amount: u64 = kani::any();
    let vested_amount: u64 = kani::any();
    let amount: u64 = kani::any();
    let total_staked: u64 = kani::any();

    kani::assume(initial_amount > 0);
    kani::assume(initial_amount <= NUMERIC_AMOUNT_MAX);
    kani::assume(amount < MIN_DISTRIBUTE_AMOUNT);
    kani::assume(total_staked > 0);
    kani::assume(total_staked <= NUMERIC_AMOUNT_MAX);

    let elapsed: i64 = ONE_HOUR / 2;
    let start_time: i64 = ONE_HOUR;
    let now = start_time + elapsed;
    let due = ((initial_amount as u128 * elapsed as u128) / ONE_HOUR as u128) as u64;
    kani::assume(vested_amount <= due);
    kani::assume(due < initial_amount);

    let mut v = vesting(initial_amount, vested_amount, start_time);
    let mut t = treasury(total_staked);

    v.distribute(amount, &clock(now), &mut t).unwrap();

    let paid = due - vested_amount;
    assert!(t.rewards_factor == Numeric::from_fraction(paid, total_staked));
    assert!(v.initial_amount == initial_amount + amount);
    assert!(v.vested_amount == due);
    assert!(v.start_time == start_time);
    assert!(paid + (v.initial_amount - v.vested_amount) == initial_amount - vested_amount + amount);
    assert!(schedule_vested_at(&v, start_time + ONE_HOUR) == v.initial_amount);
}

// ---------------------------------------------------------------------------
// Stake::update_rewards / deposit / withdraw / claim
// ---------------------------------------------------------------------------

/// `update_rewards` accrues rewards without panic, keeps them non-decreasing,
/// syncs `stake.rewards_factor`, and is idempotent when factors are unchanged.
///
/// Assumes:
/// - `1 <= total_staked <= NUMERIC_AMOUNT_MAX`, `balance <= total_staked`
/// - `dist <= NUMERIC_AMOUNT_MAX` applied as `from_fraction(dist, total_staked)`
/// - stake starts synced at zero with zero rewards; vesting complete
#[kani::proof]
fn proof_update_rewards_numeric_accrual() {
    let total_staked: u64 = kani::any();
    let balance: u64 = kani::any();
    let dist: u64 = kani::any();

    kani::assume(total_staked > 0);
    kani::assume(total_staked <= NUMERIC_AMOUNT_MAX);
    kani::assume(balance <= total_staked);
    kani::assume(dist <= NUMERIC_AMOUNT_MAX);

    let mut t = treasury(total_staked);
    t.rewards_factor = Numeric::from_fraction(dist, total_staked);
    let mut v = vesting(0, 0, 0);
    let mut s = stake(balance);
    let old_rewards = s.rewards;

    s.update_rewards(&clock(0), &mut t, &mut v).unwrap();

    assert!(s.rewards >= old_rewards);
    assert!(s.lifetime_rewards >= s.rewards - old_rewards);
    assert!(s.rewards_factor == t.rewards_factor);
    // Personal accrual is at most the distributed amount when this stake holds
    // the entire pool; otherwise strictly less in exact arithmetic, and still
    // bounded by `dist` after floor.
    assert!(s.rewards <= dist);

    let rewards_after = s.rewards;
    s.update_rewards(&clock(0), &mut t, &mut v).unwrap();
    assert!(s.rewards == rewards_after);
}

/// `deposit` increases stake and treasury by the same `actual <= amount`,
/// preserving `stake.balance <= treasury.total_staked`.
///
/// Assumes:
/// - synced rewards factors; complete vesting
/// - `stake.balance <= treasury.total_staked <= NUMERIC_AMOUNT_MAX`
/// - `sender_amount <= NUMERIC_AMOUNT_MAX`
/// - post-deposit balances stay within `NUMERIC_AMOUNT_MAX`
#[kani::proof]
fn proof_deposit_updates_balances() {
    let balance: u64 = kani::any();
    let total_staked: u64 = kani::any();
    let amount: u64 = kani::any();
    let sender_amount: u64 = kani::any();

    kani::assume(balance <= total_staked);
    kani::assume(total_staked <= NUMERIC_AMOUNT_MAX);
    kani::assume(sender_amount <= NUMERIC_AMOUNT_MAX);

    let actual = amount.min(sender_amount);
    kani::assume(balance <= NUMERIC_AMOUNT_MAX - actual);
    kani::assume(total_staked <= NUMERIC_AMOUNT_MAX - actual);

    let mut s = stake(balance);
    let mut t = treasury(total_staked);
    let mut v = vesting(0, 0, 0);
    let sender = token_sender(sender_amount);

    let got = s
        .deposit(amount, &clock(1_000), &mut t, &sender, &mut v)
        .unwrap();

    assert!(got == actual);
    assert!(s.balance == balance + actual);
    assert!(t.total_staked == total_staked + actual);
    assert!(s.balance <= t.total_staked);
}

/// `withdraw` decreases stake and treasury by the same `actual <= old_balance`,
/// never underflows, preserves `stake.balance <= treasury.total_staked`.
///
/// Assumes:
/// - synced rewards factors; complete vesting
/// - `stake.balance <= treasury.total_staked <= NUMERIC_AMOUNT_MAX`
#[kani::proof]
fn proof_withdraw_updates_balances() {
    let balance: u64 = kani::any();
    let total_staked: u64 = kani::any();
    let amount: u64 = kani::any();

    kani::assume(balance <= total_staked);
    kani::assume(total_staked <= NUMERIC_AMOUNT_MAX);

    let mut s = stake(balance);
    let mut t = treasury(total_staked);
    let mut v = vesting(0, 0, 0);

    let got = s.withdraw(amount, &clock(1_000), &mut t, &mut v).unwrap();
    let actual = amount.min(balance);

    assert!(got == actual);
    assert!(s.balance == balance - actual);
    assert!(t.total_staked == total_staked - actual);
    assert!(s.balance <= t.total_staked);
}

/// `claim` decreases `stake.rewards` by exact `claimed <= old_rewards`.
///
/// Assumes:
/// - synced rewards factors; complete vesting (no accrual)
/// - `old_rewards <= NUMERIC_AMOUNT_MAX`
#[kani::proof]
fn proof_claim_decreases_rewards() {
    let old_rewards: u64 = kani::any();
    let amount: u64 = kani::any();

    kani::assume(old_rewards <= NUMERIC_AMOUNT_MAX);

    let mut s = stake(0);
    s.rewards = old_rewards;
    let mut t = treasury(0);
    let mut v = vesting(0, 0, 0);

    let claimed = s.claim(amount, &clock(1_000), &mut t, &mut v).unwrap();
    let expected = amount.min(old_rewards);

    assert!(claimed == expected);
    assert!(s.rewards == old_rewards - claimed);
}

/// Two-staker solvency: after a full-hour vest of `amount`, claims from A and B
/// never exceed `amount` (no inflation from rounding).
///
/// Skips `distribute`'s schedule rewrite (already covered elsewhere) and starts
/// from a fresh vesting schedule of `amount`, then claims at `ONE_HOUR`.
///
/// Assumes:
/// - `1 <= bal_a + bal_b == total_staked <= SOLVENCY_AMOUNT_MAX`
/// - `amount <= SOLVENCY_AMOUNT_MAX`
#[kani::proof]
fn proof_two_staker_solvency_no_over_distribution() {
    let bal_a: u64 = kani::any();
    let bal_b: u64 = kani::any();
    let amount: u64 = kani::any();

    kani::assume(bal_a <= SOLVENCY_AMOUNT_MAX);
    kani::assume(bal_b <= SOLVENCY_AMOUNT_MAX - bal_a);
    let total_staked = bal_a + bal_b;
    kani::assume(total_staked > 0);
    kani::assume(amount <= SOLVENCY_AMOUNT_MAX);

    let mut t = treasury(total_staked);
    let mut v = vesting(amount, 0, 0);
    let mut a = stake(bal_a);
    let mut b = stake(bal_b);

    let claimed_a = a.claim(u64::MAX, &clock(ONE_HOUR), &mut t, &mut v).unwrap();
    let claimed_b = b.claim(u64::MAX, &clock(ONE_HOUR), &mut t, &mut v).unwrap();

    assert!(claimed_a <= amount);
    assert!(claimed_b <= amount);
    assert!(claimed_a as u128 + claimed_b as u128 <= amount as u128);
}
