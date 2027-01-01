//! Compound happy path, opt-in guard, 1-day boundary, zero-rewards, and the ignored legacy Deposit arg.

mod common;

use common::{
    assert_ix_error, check_invariants, ensure_ata, fund_keypair, lamports, replace_account,
    stake_tokens_address, token_amount, warp_forward, Harness,
};
use ore_stake_api::consts::{ONE_DAY, ONE_HOUR};
use ore_stake_api::state::Stake;
use steel::{Discriminator, Numeric};
use steel_fuzz::solana_sdk::account::Account;
use steel_fuzz::solana_sdk::instruction::InstructionError;
use steel_fuzz::solana_sdk::native_token::LAMPORTS_PER_SOL;
use steel_fuzz::solana_sdk::signature::Keypair;
use steel_fuzz::solana_sdk::signer::Signer;

const ALLOW: u64 = 1;
const DEPOSIT: u64 = 100_000;
const DIST: u64 = 50_000;

fn setup_compoundable(allow: u64) -> (Harness, Keypair) {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    h.exec_ok(
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), DEPOSIT, allow, 0),
        &[&staker],
    );

    let distributor = h.distributor.insecure_clone();
    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), DIST),
        &[&distributor],
    );
    warp_forward(&mut h.env, ONE_DAY + 1);
    (h, staker)
}

#[test]
fn compound_happy_path_moves_rewards_without_paying_signer() {
    let (mut h, staker) = setup_compoundable(ALLOW);
    let compounder = fund_keypair(&mut h.env);
    let stake_addr = ore_stake_api::state::stake_pda(staker.pubkey()).0;
    let stake_tokens = stake_tokens_address(&staker.pubkey());

    let mut account = h.env.get_account(&stake_addr).expect("stake account");
    let mut legacy: Stake = bytemuck::pod_read_unaligned(&account.data[8..]);
    legacy.legacy_compound_fee_reserve = 50_000;
    account.data[8..].copy_from_slice(bytemuck::bytes_of(&legacy));
    account.lamports += 50_000;
    h.env.set_account(stake_addr, account);

    let stake_before = h.stake_of(&staker.pubkey()).expect("stake");
    let treasury_before = h.treasury();
    let vault_before = h.treasury_tokens_balance();
    let stake_ata_before = common::token_amount(&h.env, &stake_tokens);
    let compounder_lamports_before = lamports(&h.env, &compounder.pubkey());
    let stake_lamports_before = lamports(&h.env, &stake_addr);

    h.exec_ok(
        ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey()),
        &[&compounder],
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
    assert_eq!(
        lamports(&h.env, &compounder.pubkey()),
        compounder_lamports_before
    );
    assert_eq!(lamports(&h.env, &stake_addr), stake_lamports_before);

    check_invariants(&h.env, &[staker.pubkey()], Numeric::ZERO).expect("invariants");
}

#[test]
fn compound_rejects_without_opt_in() {
    let (mut h, staker) = setup_compoundable(0);
    let compounder = fund_keypair(&mut h.env);
    assert_ix_error(
        &h.env.execute_instruction(
            ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey()),
            &[&compounder],
        ),
        InstructionError::InvalidAccountData,
        "allow_permissionless_compound == 0",
    );
    assert_ix_error(
        &h.env.execute_instruction(
            ore_stake_api::sdk::compound(staker.pubkey(), staker.pubkey()),
            &[&staker],
        ),
        InstructionError::InvalidAccountData,
        "owner compound without opt-in",
    );
}

#[test]
fn compound_rejects_before_one_day_and_succeeds_at_boundary() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    h.exec_ok(
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), DEPOSIT, ALLOW, 0),
        &[&staker],
    );

    let distributor = h.distributor.insecure_clone();
    h.exec_ok(
        ore_stake_api::sdk::distribute(distributor.pubkey(), DIST),
        &[&distributor],
    );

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

    let mut clock = h.env.clock();
    clock.unix_timestamp = stake.last_claim_at + ONE_DAY + 1;
    h.env.set_clock(clock);

    h.exec_ok(ix, &[&compounder]);
    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    assert_eq!(stake.rewards, 0);
    assert!(stake.balance > DEPOSIT);
}

#[test]
fn compound_zero_rewards_is_ok_without_paying_signer() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    h.exec_ok(
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), DEPOSIT, ALLOW, 0),
        &[&staker],
    );
    warp_forward(&mut h.env, ONE_DAY + 1);

    let compounder = fund_keypair(&mut h.env);
    let compounder_before = lamports(&h.env, &compounder.pubkey());
    let stake_before = h.stake_of(&staker.pubkey()).expect("stake");
    let balance_before = stake_before.balance;

    h.exec_ok(
        ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey()),
        &[&compounder],
    );

    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    assert_eq!(stake.balance, balance_before);
    assert_eq!(stake.rewards, 0);
    assert_eq!(lamports(&h.env, &compounder.pubkey()), compounder_before);
}

#[test]
fn deposit_does_not_collect_legacy_compound_fee_deposit() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let stake_addr = ore_stake_api::state::stake_pda(staker.pubkey()).0;

    h.exec_ok(
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), DEPOSIT, ALLOW, 50_000),
        &[&staker],
    );

    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    assert_eq!(stake.allow_permissionless_compound, ALLOW);
    assert_eq!(stake.legacy_compound_fee_reserve, 0);
    let rent_min = h
        .env
        .svm()
        .minimum_balance_for_rent_exemption(h.env.get_account(&stake_addr).unwrap().data.len());
    assert_eq!(lamports(&h.env, &stake_addr), rent_min);
}

#[test]
fn compound_rejects_forged_stake_at_non_pda_address() {
    let (mut h, staker) = setup_compoundable(ALLOW);
    let attacker = Keypair::new();
    let forged = Stake {
        authority: attacker.pubkey(),
        balance: 0,
        allow_permissionless_compound: 1,
        legacy_compound_fee_reserve: 1,
        last_claim_at: 0,
        last_deposit_at: 0,
        last_withdraw_at: 0,
        rewards_factor: Numeric::ZERO,
        rewards: 2_000_000,
        lifetime_rewards: 0,
    };
    let mut data = vec![0u8; Stake::SIZE];
    data[0] = Stake::discriminator();
    data[8..].copy_from_slice(bytemuck::bytes_of(&forged));
    h.env.set_account(
        attacker.pubkey(),
        Account {
            lamports: LAMPORTS_PER_SOL,
            data,
            owner: ore_stake_api::ID,
            executable: false,
            rent_epoch: 0,
        },
    );
    let attacker_ata = ensure_ata(&mut h.env, &attacker.pubkey());
    let treasury_before = h.treasury_tokens_balance();
    let compounder = fund_keypair(&mut h.env);
    let ix = ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey());
    let ix = replace_account(&replace_account(&ix, 2, attacker.pubkey()), 3, attacker_ata);
    assert_ix_error(
        &h.env.execute_instruction(ix, &[&compounder]),
        InstructionError::InvalidSeeds,
        "compound forged stake at non-PDA address",
    );
    assert_eq!(token_amount(&h.env, &attacker_ata), 0);
    assert_eq!(h.treasury_tokens_balance(), treasury_before);
}
