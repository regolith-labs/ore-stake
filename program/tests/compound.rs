//! Compound happy path, guard failures, 1-day boundary, and zero-rewards path.

mod common;

use common::{
    assert_ix_error, check_invariants, fund_keypair, lamports, stake_tokens_address, warp_forward,
    Harness,
};
use ore_stake_api::consts::{ONE_DAY, ONE_HOUR};
use steel::Numeric;
use steel_fuzz::solana_sdk::instruction::InstructionError;
use steel_fuzz::solana_sdk::signer::Signer;

const COMPOUND_FEE: u64 = 10_000;
const COMPOUND_RESERVE: u64 = 50_000;
const DEPOSIT: u64 = 100_000;
const DIST: u64 = 50_000;

fn setup_compoundable() -> (Harness, steel_fuzz::solana_sdk::signature::Keypair) {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let deposit = ore_stake_api::sdk::deposit(
        staker.pubkey(),
        payer.pubkey(),
        DEPOSIT,
        COMPOUND_FEE,
        COMPOUND_RESERVE,
    );
    assert!(h.env.execute_instruction(deposit, &[&staker]).is_ok());

    let distributor = h.distributor.insecure_clone();
    let dist = ore_stake_api::sdk::distribute(distributor.pubkey(), DIST);
    assert!(h.env.execute_instruction(dist, &[&distributor]).is_ok());

    // Vest fully and satisfy the > ONE_DAY compound gate.
    warp_forward(&mut h.env, ONE_DAY + 1);
    (h, staker)
}

#[test]
fn compound_happy_path_moves_rewards_and_pays_fee() {
    let (mut h, staker) = setup_compoundable();
    let compounder = fund_keypair(&mut h.env);
    let stake_addr = ore_stake_api::state::stake_pda(staker.pubkey()).0;
    let stake_tokens = stake_tokens_address(&staker.pubkey());

    let stake_before = h.stake_of(&staker.pubkey()).expect("stake");
    let treasury_before = h.treasury();
    let vault_before = h.treasury_tokens_balance();
    let stake_ata_before = common::token_amount(&h.env, &stake_tokens);
    let compounder_lamports_before = lamports(&h.env, &compounder.pubkey());
    let stake_lamports_before = lamports(&h.env, &stake_addr);
    let reserve_before = stake_before.compound_fee_reserve;

    let ix = ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey());
    let outcome = h.env.execute_instruction(ix, &[&compounder]);
    assert!(
        outcome.is_ok(),
        "compound failed: {:?}",
        outcome.as_ref().err()
    );

    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    let treasury = h.treasury();
    let compounded = stake.balance - stake_before.balance;

    assert!(compounded > 0, "expected non-zero compound amount");
    assert_eq!(stake.rewards, 0);
    assert_eq!(
        treasury.total_staked,
        treasury_before.total_staked + compounded
    );
    assert_eq!(
        common::token_amount(&h.env, &stake_tokens),
        stake_ata_before + compounded
    );
    assert_eq!(h.treasury_tokens_balance(), vault_before - compounded);
    assert_eq!(stake.compound_fee_reserve, reserve_before - COMPOUND_FEE);
    assert_eq!(
        lamports(&h.env, &compounder.pubkey()),
        compounder_lamports_before + COMPOUND_FEE
    );
    assert_eq!(
        lamports(&h.env, &stake_addr),
        stake_lamports_before - COMPOUND_FEE
    );

    let rent_min = h
        .env
        .svm()
        .minimum_balance_for_rent_exemption(h.env.get_account(&stake_addr).unwrap().data.len());
    assert!(
        lamports(&h.env, &stake_addr) >= rent_min,
        "stake must remain rent-exempt after fee"
    );

    check_invariants(&h.env, &[staker.pubkey()], Numeric::ZERO).expect("invariants");
}

#[test]
fn compound_rejects_zero_compound_fee() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let deposit = ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), DEPOSIT, 0, 0);
    assert!(h.env.execute_instruction(deposit, &[&staker]).is_ok());

    let distributor = h.distributor.insecure_clone();
    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), DIST),
            &[&distributor]
        )
        .is_ok());
    warp_forward(&mut h.env, ONE_DAY + 1);

    let compounder = fund_keypair(&mut h.env);
    let ix = ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey());
    assert_ix_error(
        &h.env.execute_instruction(ix, &[&compounder]),
        InstructionError::InvalidAccountData,
        "compound_fee == 0",
    );
}

#[test]
fn compound_rejects_insufficient_fee_reserve() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    // Fee configured above the deposited reserve.
    let deposit = ore_stake_api::sdk::deposit(
        staker.pubkey(),
        payer.pubkey(),
        DEPOSIT,
        COMPOUND_FEE,
        COMPOUND_FEE / 2,
    );
    assert!(h.env.execute_instruction(deposit, &[&staker]).is_ok());

    let distributor = h.distributor.insecure_clone();
    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), DIST),
            &[&distributor]
        )
        .is_ok());
    warp_forward(&mut h.env, ONE_DAY + 1);

    let compounder = fund_keypair(&mut h.env);
    let ix = ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey());
    assert_ix_error(
        &h.env.execute_instruction(ix, &[&compounder]),
        InstructionError::InvalidAccountData,
        "compound_fee_reserve < compound_fee",
    );
}

#[test]
fn compound_rejects_before_one_day_and_succeeds_at_boundary() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let deposit = ore_stake_api::sdk::deposit(
        staker.pubkey(),
        payer.pubkey(),
        DEPOSIT,
        COMPOUND_FEE,
        COMPOUND_RESERVE,
    );
    assert!(h.env.execute_instruction(deposit, &[&staker]).is_ok());

    let distributor = h.distributor.insecure_clone();
    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), DIST),
            &[&distributor]
        )
        .is_ok());

    // Vest rewards, but stay at exactly ONE_DAY (guard is strict `<`).
    warp_forward(&mut h.env, ONE_HOUR);
    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    let mut clock = h.env.clock();
    clock.unix_timestamp = stake.last_claim_at + ONE_DAY;
    h.env.set_clock(clock);

    let compounder = fund_keypair(&mut h.env);
    let ix = ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey());
    assert_ix_error(
        &h.env.execute_instruction(ix.clone(), &[&compounder]),
        InstructionError::InvalidAccountData,
        "exactly ONE_DAY since last_claim_at",
    );

    // First succeeding boundary: last_claim_at + ONE_DAY + 1.
    let mut clock = h.env.clock();
    clock.unix_timestamp = stake.last_claim_at + ONE_DAY + 1;
    h.env.set_clock(clock);

    let reserve_before = h
        .stake_of(&staker.pubkey())
        .expect("stake")
        .compound_fee_reserve;
    assert!(h.env.execute_instruction(ix, &[&compounder]).is_ok());
    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    assert_eq!(stake.compound_fee_reserve, reserve_before - COMPOUND_FEE);
    assert_eq!(stake.rewards, 0);
    assert!(stake.balance > DEPOSIT);
}

#[test]
fn compound_zero_rewards_is_ok_without_charging_fee() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let deposit = ore_stake_api::sdk::deposit(
        staker.pubkey(),
        payer.pubkey(),
        DEPOSIT,
        COMPOUND_FEE,
        COMPOUND_RESERVE,
    );
    assert!(h.env.execute_instruction(deposit, &[&staker]).is_ok());
    // No Distribute → nothing to compound.
    warp_forward(&mut h.env, ONE_DAY + 1);

    let compounder = fund_keypair(&mut h.env);
    let compounder_before = lamports(&h.env, &compounder.pubkey());
    let stake_before = h.stake_of(&staker.pubkey()).expect("stake");
    let balance_before = stake_before.balance;
    let reserve_before = stake_before.compound_fee_reserve;

    let ix = ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey());
    assert!(
        h.env.execute_instruction(ix, &[&compounder]).is_ok(),
        "zero-rewards compound should Ok"
    );

    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    assert_eq!(stake.balance, balance_before);
    assert_eq!(stake.rewards, 0);
    assert_eq!(stake.compound_fee_reserve, reserve_before);
    assert_eq!(lamports(&h.env, &compounder.pubkey()), compounder_before);
}
