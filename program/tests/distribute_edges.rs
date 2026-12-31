//! Distribute edge cases and empty-pool mid-vesting reproduction on the compiled `.so`.

mod common;

use common::{assert_ix_error, check_invariants, warp_forward, Harness};
use ore_stake_api::consts::{MIN_DISTRIBUTE_AMOUNT, ONE_HOUR};
use ore_stake_api::error::OreStakeError;
use steel::Numeric;
use steel_fuzz::solana_sdk::instruction::InstructionError;
use steel_fuzz::solana_sdk::signer::Signer;

fn custom(err: OreStakeError) -> InstructionError {
    InstructionError::Custom(err as u32)
}

#[test]
fn distribute_with_empty_pool_fails_no_deposits() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let distributor = h.distributor.insecure_clone();
    let treasury_before = h.treasury();
    let vesting_before = h.vesting();
    let vault_before = h.treasury_tokens_balance();

    assert_eq!(treasury_before.total_staked, 0);
    assert_ix_error(
        &h.env.execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 10_000),
            &[&distributor],
        ),
        custom(OreStakeError::NoDeposits),
        "distribute with total_staked == 0",
    );

    let treasury = h.treasury();
    let vesting = h.vesting();
    assert_eq!(treasury.total_staked, treasury_before.total_staked);
    assert_eq!(treasury.rewards_factor, treasury_before.rewards_factor);
    assert_eq!(vesting.initial_amount, vesting_before.initial_amount);
    assert_eq!(vesting.vested_amount, vesting_before.vested_amount);
    assert_eq!(vesting.start_time, vesting_before.start_time);
    assert_eq!(h.treasury_tokens_balance(), vault_before);
}

#[test]
fn distribute_twice_same_second_preserves_solvency() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let authorities = [staker.pubkey()];

    h.exec_ok(
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), 200_000, 0, 0),
        &[&staker],
    );
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    let ts = h.env.clock().unix_timestamp;
    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), 30_000),
        &[&distributor],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.env.clock().unix_timestamp, ts);

    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), 20_000),
        &[&distributor],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.env.clock().unix_timestamp, ts);

    let vesting = h.vesting();
    assert_eq!(vesting.initial_amount, 50_000);
    assert!(vesting.vested_amount <= vesting.initial_amount);
    assert_eq!(rf, h.treasury().rewards_factor);
}

#[test]
fn distribute_mid_hour_restart_preserves_invariants() {
    let mut h = Harness::new(2, 1_000_000, MIN_DISTRIBUTE_AMOUNT * 2);
    let s0 = h.stakers[0].insecure_clone();
    let s1 = h.stakers[1].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let authorities = [s0.pubkey(), s1.pubkey()];

    for (staker, amt) in [(&s0, 100_000u64), (&s1, 100_000u64)] {
        h.exec_ok(
            ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), amt, 0, 0),
            &[staker],
        );
    }
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), MIN_DISTRIBUTE_AMOUNT),
        &[&distributor],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    warp_forward(&mut h.env, ONE_HOUR / 2);
    h.exec_ok(ore_stake_api::sdk::claim(s0.pubkey(), 0), &[&s0]);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    let vested_mid = h.vesting().vested_amount;
    assert!(vested_mid > 0);

    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), MIN_DISTRIBUTE_AMOUNT),
        &[&distributor],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    let vesting = h.vesting();
    assert_eq!(
        vesting.initial_amount,
        MIN_DISTRIBUTE_AMOUNT * 2 - vested_mid
    );
    assert_eq!(vesting.vested_amount, 0);
    assert_eq!(vesting.start_time, h.env.clock().unix_timestamp);
    assert_eq!(rf, h.treasury().rewards_factor);
}

#[test]
fn distribute_ore_liq_dust_succeeds() {
    let mut h = Harness::new(1, 1_000_000, MIN_DISTRIBUTE_AMOUNT + 26);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let authorities = [staker.pubkey()];

    h.exec_ok(
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), 200_000, 0, 0),
        &[&staker],
    );
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), MIN_DISTRIBUTE_AMOUNT),
        &[&distributor],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    let start = h.vesting().start_time;
    warp_forward(&mut h.env, ONE_HOUR / 2);

    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), 26),
        &[&distributor],
    );
    check_invariants(&h.env, &authorities, rf).unwrap();
    let vesting = h.vesting();
    assert_eq!(vesting.initial_amount, MIN_DISTRIBUTE_AMOUNT + 26);
    assert_eq!(vesting.start_time, start);
    assert_eq!(h.treasury_tokens_balance(), MIN_DISTRIBUTE_AMOUNT + 26);
}

#[test]
fn empty_pool_mid_vesting_reproduction() {
    let mut h = Harness::new(2, 2_000_000, 5_000_000);
    let s0 = h.stakers[0].insecure_clone();
    let s1 = h.stakers[1].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let authorities = [s0.pubkey(), s1.pubkey()];

    const STAKE_AMT: u64 = 100_000;
    const DIST_AMT: u64 = 36_000;

    h.exec_ok(
        ore_stake_api::sdk::deposit(s0.pubkey(), payer.pubkey(), STAKE_AMT, 0, 0),
        &[&s0],
    );
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), DIST_AMT),
        &[&distributor],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    let start = h.vesting().start_time;
    assert_eq!(h.vesting().initial_amount, DIST_AMT);
    assert_eq!(h.vesting().vested_amount, 0);

    warp_forward(&mut h.env, ONE_HOUR / 2);
    h.exec_ok(ore_stake_api::sdk::withdraw(s0.pubkey(), u64::MAX), &[&s0]);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.treasury().total_staked, 0);
    let vested_at_empty = h.vesting().vested_amount;
    let factor_at_empty = h.treasury().rewards_factor;
    assert!(vested_at_empty > 0 && vested_at_empty < DIST_AMT);
    let rewards_on_s0 = h.stake_of(&s0.pubkey()).unwrap().rewards;
    assert!(
        rewards_on_s0 == vested_at_empty || rewards_on_s0 + 1 == vested_at_empty,
        "sole staker should capture mid-hour vest (±1 dust): rewards={rewards_on_s0} vested={vested_at_empty}"
    );

    // Standalone vest while empty: claim(0) calls update_rewards → vest with total_staked==0.
    warp_forward(&mut h.env, ONE_HOUR / 8);
    h.exec_ok(ore_stake_api::sdk::claim(s0.pubkey(), 0), &[&s0]);
    assert!(h.vesting().vested_amount > vested_at_empty);
    assert_eq!(h.treasury().rewards_factor, factor_at_empty);

    let vesting_after = h.vesting();
    let orphaned = vesting_after.vested_amount - vested_at_empty;
    assert!(orphaned > 0);
    assert!(vesting_after.vested_amount < vesting_after.initial_amount);
    assert_eq!(vesting_after.start_time, start);

    h.exec_ok(
        ore_stake_api::sdk::deposit(s1.pubkey(), payer.pubkey(), STAKE_AMT, 0, 0),
        &[&s1],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), 10_000),
        &[&distributor],
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    h.exec_ok(ore_stake_api::sdk::claim(s0.pubkey(), u64::MAX), &[&s0]);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.stake_of(&s0.pubkey()).unwrap().rewards, 0);

    warp_forward(&mut h.env, ONE_HOUR);
    h.exec_ok(ore_stake_api::sdk::claim(s1.pubkey(), u64::MAX), &[&s1]);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    let vault = h.treasury_tokens_balance();
    let vesting = h.vesting();
    let unvested = vesting.initial_amount.saturating_sub(vesting.vested_amount);
    assert!(
        vault - unvested >= orphaned,
        "orphaned vault surplus: vault={vault} unvested={unvested} orphaned={orphaned}"
    );
    assert_eq!(rf, h.treasury().rewards_factor);
}
