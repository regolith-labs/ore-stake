//! Seeded multi-step invariant fuzzing via steel-fuzz `SequenceFuzzer`.

mod common;

use std::cell::Cell;

use common::{check_invariants, fund_keypair, Harness};
use ore_stake_api::consts::{ONE_DAY, ONE_HOUR};
use ore_stake_api::state::{Stake, Treasury};
use steel::Numeric;
use steel_fuzz::rand::Rng;
use steel_fuzz::solana_sdk::clock::Clock;
use steel_fuzz::solana_sdk::compute_budget::ComputeBudgetInstruction;
use steel_fuzz::solana_sdk::pubkey::Pubkey;
use steel_fuzz::solana_sdk::signature::Keypair;
use steel_fuzz::solana_sdk::signer::Signer;
use steel_fuzz::{FuzzEnv, GeneratedStep, SequenceFuzzer};

#[derive(Clone, Copy)]
enum Action {
    Deposit,
    Withdraw,
    WithdrawAll,
    Distribute,
    Claim,
    Compound,
    Close,
    AdvanceClock,
}

struct FuzzState {
    stakers: Vec<Keypair>,
    distributor: Keypair,
    compounder: Keypair,
    payer: Keypair,
    rewards_factor: Cell<Numeric>,
}

impl FuzzState {
    fn authorities(&self) -> Vec<Pubkey> {
        self.stakers.iter().map(|s| s.pubkey()).collect()
    }
}

fn pick_action(rng: &mut impl Rng, step: usize) -> Action {
    if step < 3 {
        return match rng.gen_range(0..3) {
            0 => Action::Deposit,
            1 => Action::Distribute,
            _ => Action::AdvanceClock,
        };
    }
    match rng.gen_range(0..10) {
        0 => Action::Deposit,
        1 => Action::Withdraw,
        2 => Action::WithdrawAll,
        3 => Action::Distribute,
        4 | 5 => Action::Claim,
        6 => Action::Compound,
        7 => Action::Close,
        _ => Action::AdvanceClock,
    }
}

fn pick_amount(rng: &mut impl Rng, max_inclusive: u64) -> u64 {
    if max_inclusive == 0 {
        return 0;
    }
    match rng.gen_range(0..8) {
        0 => 0,
        1 => 1,
        2 => max_inclusive,
        3 => u64::MAX,
        _ => rng.gen_range(1..=max_inclusive),
    }
}

fn advance_clock_step(env: &mut FuzzEnv, rng: &mut impl Rng) -> GeneratedStep {
    let mut clock: Clock = env.clock();
    let delta = rng.gen_range(1..=ONE_HOUR);
    clock.unix_timestamp = clock.unix_timestamp.saturating_add(delta);
    clock.slot = clock.slot.saturating_add(rng.gen_range(1..64));
    let ts = clock.unix_timestamp;
    env.set_clock(clock);
    // SequenceFuzzer always executes at least one ix; clock is a sysvar write
    // outside the tx, so pair it with a no-op compute-budget instruction.
    GeneratedStep {
        label: format!("warp-ts{ts}"),
        instructions: vec![ComputeBudgetInstruction::set_compute_unit_limit(200_000)],
        signers: vec![],
    }
}

fn generate_step(
    state: &mut FuzzState,
    env: &mut FuzzEnv,
    rng: &mut impl Rng,
    step: usize,
) -> Option<GeneratedStep> {
    for _ in 0..16 {
        let action = pick_action(rng, step);
        let staker_idx = rng.gen_range(0..state.stakers.len());
        let staker = state.stakers[staker_idx].insecure_clone();
        let stake_addr = ore_stake_api::state::stake_pda(staker.pubkey()).0;
        let stake = common::try_read_account::<Stake>(env, &stake_addr);

        match action {
            Action::Deposit => {
                let amount = match rng.gen_range(0..6) {
                    0 => 1,
                    1 => u64::MAX,
                    _ => rng.gen_range(1..50_000u64),
                };
                let ata = common::ensure_ata(env, &staker.pubkey());
                let bal = common::token_amount(env, &ata);
                // Cap funded amount so u64::MAX still deposits whatever the ATA holds.
                let fund_target = amount.min(100_000);
                if bal < fund_target {
                    common::mint_ore_to(env, &state.payer, &ata, fund_target - bal + 10_000);
                }
                let compound_fee = if rng.gen_bool(0.3) {
                    rng.gen_range(1_000..20_000u64)
                } else {
                    0
                };
                let compound_fee_deposit = if compound_fee > 0 {
                    compound_fee.saturating_mul(3)
                } else {
                    0
                };
                return Some(GeneratedStep {
                    label: format!("deposit-s{staker_idx}-amt{amount}"),
                    instructions: vec![ore_stake_api::sdk::deposit(
                        staker.pubkey(),
                        state.payer.pubkey(),
                        amount,
                        compound_fee,
                        compound_fee_deposit,
                    )],
                    signers: vec![staker],
                });
            }
            Action::Withdraw | Action::WithdrawAll => {
                if stake.is_none() {
                    continue;
                }
                let stake = stake.unwrap();
                if stake.balance == 0 {
                    continue;
                }
                let amount = if matches!(action, Action::WithdrawAll) || rng.gen_bool(0.25) {
                    u64::MAX
                } else {
                    pick_amount(rng, stake.balance)
                };
                if amount == 0 {
                    continue;
                }
                return Some(GeneratedStep {
                    label: format!("withdraw-s{staker_idx}-amt{amount}"),
                    instructions: vec![ore_stake_api::sdk::withdraw(staker.pubkey(), amount)],
                    signers: vec![staker],
                });
            }
            Action::Distribute => {
                let treasury =
                    common::read_account::<Treasury>(env, &ore_stake_api::state::treasury_pda().0);
                if treasury.total_staked == 0 {
                    // Prefer refill over a guaranteed NoDeposits failure (fuzzer
                    // requires successful txs). Force a deposit next loop.
                    continue;
                }
                // Distribute asserts sender.amount() >= amount (no clamp), so keep
                // amounts fundable. u64::MAX is covered on deposit/withdraw/claim.
                let amount = match rng.gen_range(0..5) {
                    0 => 1,
                    _ => rng.gen_range(1..20_000u64),
                };
                let ata = common::ensure_ata(env, &state.distributor.pubkey());
                let bal = common::token_amount(env, &ata);
                if bal < amount {
                    common::mint_ore_to(env, &state.payer, &ata, amount - bal + 5_000);
                }
                let distributor = state.distributor.insecure_clone();
                return Some(GeneratedStep {
                    label: format!("distribute-amt{amount}"),
                    instructions: vec![ore_stake_api::sdk::distribute(
                        distributor.pubkey(),
                        amount,
                    )],
                    signers: vec![distributor],
                });
            }
            Action::Claim => {
                if stake.is_none() {
                    continue;
                }
                let stake = stake.unwrap();
                let mut clock: Clock = env.clock();
                clock.unix_timestamp = clock.unix_timestamp.saturating_add(ONE_HOUR / 4);
                env.set_clock(clock);
                // Mix partial claims with u64::MAX / 0.
                let amount = pick_amount(rng, stake.rewards.max(1));
                return Some(GeneratedStep {
                    label: format!("claim-s{staker_idx}-amt{amount}"),
                    instructions: vec![ore_stake_api::sdk::claim(staker.pubkey(), amount)],
                    signers: vec![staker],
                });
            }
            Action::Compound => {
                if stake.is_none() {
                    continue;
                }
                let stake = stake.unwrap();
                if stake.compound_fee == 0 || stake.compound_fee_reserve < stake.compound_fee {
                    continue;
                }
                let mut clock: Clock = env.clock();
                let min_ts = stake
                    .last_claim_at
                    .saturating_add(ONE_DAY)
                    .saturating_add(1);
                if clock.unix_timestamp < min_ts {
                    clock.unix_timestamp = min_ts;
                    env.set_clock(clock);
                }
                let compounder = state.compounder.insecure_clone();
                return Some(GeneratedStep {
                    label: format!("compound-s{staker_idx}"),
                    instructions: vec![ore_stake_api::sdk::compound(
                        compounder.pubkey(),
                        staker.pubkey(),
                    )],
                    signers: vec![compounder],
                });
            }
            Action::Close => {
                if stake.is_none() {
                    continue;
                }
                let stake = stake.unwrap();
                if stake.balance != 0 || stake.rewards != 0 {
                    continue;
                }
                return Some(GeneratedStep {
                    label: format!("close-s{staker_idx}"),
                    instructions: vec![ore_stake_api::sdk::close(staker.pubkey())],
                    signers: vec![staker],
                });
            }
            Action::AdvanceClock => return Some(advance_clock_step(env, rng)),
        }
    }
    Some(advance_clock_step(env, rng))
}

#[test]
fn sequence_fuzz_invariants_seed_42() {
    run_sequence(42, 40);
}

#[test]
fn sequence_fuzz_invariants_seed_7() {
    run_sequence(7, 32);
}

#[test]
fn sequence_fuzz_invariants_seed_99() {
    run_sequence(99, 48);
}

#[test]
fn sequence_fuzz_invariants_seed_123_longer() {
    run_sequence(123, 64);
}

#[test]
fn sequence_fuzz_invariants_seed_777_pool_churn() {
    run_sequence(777, 56);
}

fn run_sequence(seed: u64, max_steps: usize) {
    let mut harness = Harness::new(3, 2_000_000, 10_000_000);
    let compounder = fund_keypair(&mut harness.env);
    let payer = harness.env.payer().insecure_clone();

    let state = FuzzState {
        stakers: harness.stakers.iter().map(|s| s.insecure_clone()).collect(),
        distributor: harness.distributor.insecure_clone(),
        compounder,
        payer: payer.insecure_clone(),
        rewards_factor: Cell::new(Numeric::ZERO),
    };

    let boot = state.stakers[0].insecure_clone();
    let boot_ix =
        ore_stake_api::sdk::deposit(boot.pubkey(), state.payer.pubkey(), 100_000, 5_000, 20_000);
    assert!(harness.env.execute_instruction(boot_ix, &[&boot]).is_ok());
    let rf = check_invariants(&harness.env, &state.authorities(), Numeric::ZERO)
        .expect("bootstrap invariants");
    state.rewards_factor.set(rf);

    let fuzzer = SequenceFuzzer::new(seed, max_steps);
    fuzzer
        .run_stateful(
            &mut harness.env,
            state,
            |state, env, rng, step| generate_step(state, env, rng, step),
            |state, env, _step| {
                let next = check_invariants(env, &state.authorities(), state.rewards_factor.get())?;
                state.rewards_factor.set(next);
                Ok(())
            },
        )
        .unwrap_or_else(|fail| panic!("{fail}"));
}

#[test]
fn happy_path_deposit_distribute_claim_withdraw_close() {
    let mut h = Harness::new(2, 1_000_000, 5_000_000);
    let s0 = h.stakers[0].insecure_clone();
    let s1 = h.stakers[1].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let authorities = vec![s0.pubkey(), s1.pubkey()];

    let mut rf = Numeric::ZERO;
    for (staker, amt) in [(&s0, 200_000u64), (&s1, 300_000u64)] {
        let ix = ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), amt, 0, 0);
        assert!(h.env.execute_instruction(ix, &[staker]).is_ok());
        rf = check_invariants(&h.env, &authorities, rf).unwrap();
    }

    let dist = ore_stake_api::sdk::distribute(distributor.pubkey(), 100_000);
    assert!(h.env.execute_instruction(dist, &[&distributor]).is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    let mut clock: Clock = h.env.clock();
    clock.unix_timestamp = clock.unix_timestamp.saturating_add(ONE_HOUR);
    h.env.set_clock(clock);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    // 200k/300k of a fully-vested 100k distribution → ~40k / ~60k within rounding.
    let ata0 = common::ensure_ata(&mut h.env, &s0.pubkey());
    let ata1 = common::ensure_ata(&mut h.env, &s1.pubkey());
    let before0 = common::token_amount(&h.env, &ata0);
    let before1 = common::token_amount(&h.env, &ata1);

    for staker in [&s0, &s1] {
        let ix = ore_stake_api::sdk::claim(staker.pubkey(), u64::MAX);
        assert!(h.env.execute_instruction(ix, &[staker]).is_ok());
        rf = check_invariants(&h.env, &authorities, rf).unwrap();
    }

    let claimed0 = common::token_amount(&h.env, &ata0) - before0;
    let claimed1 = common::token_amount(&h.env, &ata1) - before1;
    assert!(
        (39_999..=40_001).contains(&claimed0),
        "s0 claim expected ~40000, got {claimed0}"
    );
    assert!(
        (59_999..=60_001).contains(&claimed1),
        "s1 claim expected ~60000, got {claimed1}"
    );
    // Numeric fixed-point flooring can leave up to a couple of units as dust.
    assert!(
        (99_998..=100_000).contains(&(claimed0 + claimed1)),
        "claims should sum to ~100000, got {}",
        claimed0 + claimed1
    );

    for staker in [&s0, &s1] {
        let ix = ore_stake_api::sdk::withdraw(staker.pubkey(), u64::MAX);
        assert!(h.env.execute_instruction(ix, &[staker]).is_ok());
        rf = check_invariants(&h.env, &authorities, rf).unwrap();
    }

    for staker in [&s0, &s1] {
        let ix = ore_stake_api::sdk::close(staker.pubkey());
        assert!(h.env.execute_instruction(ix, &[staker]).is_ok());
        rf = check_invariants(&h.env, &authorities, rf).unwrap();
    }

    assert_eq!(h.treasury().total_staked, 0);
    assert_eq!(rf, h.treasury().rewards_factor);
}
