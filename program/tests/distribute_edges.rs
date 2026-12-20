//! Distribute edge cases and empty-pool mid-vesting reproduction on the compiled `.so`.

mod common;

use common::{assert_ix_error, check_invariants, warp_forward, Harness};
use ore_stake_api::consts::ONE_HOUR;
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

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), 200_000, 0, 0),
            &[&staker]
        )
        .is_ok());
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    let ts = h.env.clock().unix_timestamp;
    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 30_000),
            &[&distributor]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.env.clock().unix_timestamp, ts);

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 20_000),
            &[&distributor]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.env.clock().unix_timestamp, ts);

    let vesting = h.vesting();
    assert_eq!(vesting.initial_amount, 50_000);
    assert!(vesting.vested_amount <= vesting.initial_amount);
    assert_eq!(rf, h.treasury().rewards_factor);
}

#[test]
fn distribute_mid_hour_extend_preserves_invariants() {
    let mut h = Harness::new(2, 1_000_000, 5_000_000);
    let s0 = h.stakers[0].insecure_clone();
    let s1 = h.stakers[1].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let authorities = [s0.pubkey(), s1.pubkey()];

    for (staker, amt) in [(&s0, 100_000u64), (&s1, 100_000u64)] {
        assert!(h
            .env
            .execute_instruction(
                ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), amt, 0, 0),
                &[staker]
            )
            .is_ok());
    }
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 36_000),
            &[&distributor]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    warp_forward(&mut h.env, ONE_HOUR / 2);
    // Touch vesting so the mid-hour linear product is written before extend.
    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::claim(s0.pubkey(), 0), &[&s0])
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    let vested_mid = h.vesting().vested_amount;
    assert!(vested_mid > 0);

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 36_000),
            &[&distributor]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    let vesting = h.vesting();
    assert_eq!(vesting.initial_amount, 72_000);
    assert_eq!(vesting.vested_amount, vested_mid);
    assert!(vesting.vested_amount < vesting.initial_amount);
    assert_eq!(rf, h.treasury().rewards_factor);
}

#[test]
fn pool_empty_refill_then_later_distribute() {
    let mut h = Harness::new(2, 1_000_000, 5_000_000);
    let s0 = h.stakers[0].insecure_clone();
    let s1 = h.stakers[1].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let authorities = [s0.pubkey(), s1.pubkey()];

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::deposit(s0.pubkey(), payer.pubkey(), 100_000, 0, 0),
            &[&s0]
        )
        .is_ok());
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 10_000),
            &[&distributor]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    warp_forward(&mut h.env, ONE_HOUR);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::claim(s0.pubkey(), u64::MAX), &[&s0])
        .is_ok());
    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::withdraw(s0.pubkey(), u64::MAX), &[&s0])
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.treasury().total_staked, 0);

    assert_ix_error(
        &h.env.execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 5_000),
            &[&distributor],
        ),
        custom(OreStakeError::NoDeposits),
        "distribute while empty after withdraw",
    );

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::deposit(s1.pubkey(), payer.pubkey(), 75_000, 0, 0),
            &[&s1]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.treasury().total_staked, 75_000);

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 8_000),
            &[&distributor]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(rf, h.treasury().rewards_factor);
}

/// Reproduction: empty the pool mid-vesting, touch vesting while `total_staked == 0`,
/// then refill / distribute before the original hour elapses. Documents exact `.so`
/// behavior for the maintainer — no production fix in this PR.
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

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::deposit(s0.pubkey(), payer.pubkey(), STAKE_AMT, 0, 0),
            &[&s0]
        )
        .is_ok());
    let mut rf = check_invariants(&h.env, &authorities, Numeric::ZERO).unwrap();

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), DIST_AMT),
            &[&distributor]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    let start = h.vesting().start_time;
    assert_eq!(h.vesting().initial_amount, DIST_AMT);
    assert_eq!(h.vesting().vested_amount, 0);

    // Mid-hour: withdraw everything → total_staked == 0. Withdraw vests first, so
    // the staker captures the mid-hour vested share as stake.rewards.
    warp_forward(&mut h.env, ONE_HOUR / 2);
    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::withdraw(s0.pubkey(), u64::MAX), &[&s0])
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.treasury().total_staked, 0);
    let vested_at_empty = h.vesting().vested_amount;
    assert!(vested_at_empty > 0 && vested_at_empty < DIST_AMT);
    let rewards_on_s0 = h.stake_of(&s0.pubkey()).unwrap().rewards;
    // Numeric fixed-point flooring can leave 1 unit of dust vs vested_amount.
    assert!(
        rewards_on_s0 == vested_at_empty || rewards_on_s0 + 1 == vested_at_empty,
        "sole staker should capture mid-hour vest (±1 dust): rewards={rewards_on_s0} vested={vested_at_empty}"
    );

    // Touch vesting while empty via Init (no-op on already-initialized accounts)
    // then via a new Deposit, which calls update_rewards → vest with total_staked==0
    // *before* adding the new deposit.
    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::init(payer.pubkey()), &[])
        .is_ok());

    warp_forward(&mut h.env, ONE_HOUR / 4); // still before original hour ends
    let vault_before_refill = h.treasury_tokens_balance();
    let vesting_before_refill = h.vesting();
    let factor_before_refill = h.treasury().rewards_factor;

    let deposit_outcome = h.env.execute_instruction(
        ore_stake_api::sdk::deposit(s1.pubkey(), payer.pubkey(), STAKE_AMT, 0, 0),
        &[&s1],
    );

    // Observed on compiled .so: Deposit succeeds. vest() while total_staked==0 does
    // *not* return Overflow; it advances vested_amount without bumping rewards_factor
    // (orphaning the newly vested tokens in the treasury vault).
    assert!(
        deposit_outcome.is_ok(),
        "refill deposit while mid-vest empty pool failed: {:?} \
         (would indicate Overflow/blocking if Custom(2))",
        deposit_outcome.as_ref().err()
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    let vesting_after = h.vesting();
    let factor_after = h.treasury().rewards_factor;
    assert!(
        vesting_after.vested_amount > vesting_before_refill.vested_amount,
        "vest should advance while empty"
    );
    assert_eq!(
        factor_after, factor_before_refill,
        "rewards_factor must not rise while vesting into an empty pool"
    );
    assert_eq!(
        h.treasury_tokens_balance(),
        vault_before_refill,
        "orphaned vested tokens remain in the treasury vault"
    );
    assert!(
        vesting_after.vested_amount < vesting_after.initial_amount,
        "original hour has not elapsed yet"
    );
    assert_eq!(vesting_after.start_time, start);

    // Distribute before the original hour ends should also succeed (extend path),
    // not Overflow.
    let dist_outcome = h.env.execute_instruction(
        ore_stake_api::sdk::distribute(distributor.pubkey(), 10_000),
        &[&distributor],
    );
    assert!(
        dist_outcome.is_ok(),
        "mid-hour distribute after empty-pool refill failed: {:?}",
        dist_outcome.as_ref().err()
    );
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    // Original staker can still claim the rewards captured at withdraw time.
    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::claim(s0.pubkey(), u64::MAX), &[&s0])
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.stake_of(&s0.pubkey()).unwrap().rewards, 0);

    // New staker can claim their share of post-refill vesting/distributions after
    // the (extended) schedule completes — proving later claims are not blocked.
    warp_forward(&mut h.env, ONE_HOUR);
    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::claim(s1.pubkey(), u64::MAX), &[&s1])
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    let vault = h.treasury_tokens_balance();
    let vesting = h.vesting();
    let unvested = vesting.initial_amount.saturating_sub(vesting.vested_amount);
    // Orphaned tokens (vested while total_staked==0) remain as vault surplus above
    // current obligations; they are unreachable via Claim but do not block the program.
    assert!(
        vault >= unvested,
        "vault solvency after empty-pool mid-vest sequence"
    );
    assert_eq!(rf, h.treasury().rewards_factor);
}
