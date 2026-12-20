//! Adversarial account-validation coverage via steel-fuzz `AdversarialSuite`.
//!
//! Mutations that match Steel `has_seeds` / `has_owner` / `is_type` /
//! `is_signer` expectations use `assert_all_rejected`. Accounts validated with
//! `has_address` (treasury / vesting) expect `InvalidAccountData` for address
//! spoofing instead of `InvalidSeeds` — those cases are asserted separately.
//!
//! # Findings exercised by these tests
//! 1. crates.io `steel 4.0.9` `is_writable` returns `MissingRequiredSignature`
//!    instead of `Immutable` (steel-fuzz / steel git HEAD expectation).
//! 2. `Deposit`/`Withdraw`/`Claim`/`Distribute`/`Compound` do not call
//!    `is_writable()` on treasury/vesting before `as_account_mut`; LiteSVM
//!    still rejects with `ReadonlyDataModified` when those metas are stripped.
//! 3. `Withdraw`/`Claim`/`Close` do not call `is_writable()` on the stake PDA
//!    (only `has_seeds` + `as_account_mut`); missing-writable yields runtime
//!    `ReadonlyDataModified` / `ReadonlyLamportChange` rather than Steel errors.

mod common;

use common::{stake_seeds, treasury_seeds, vesting_seeds, Harness};
use ore_mint_api::consts::MINT_ADDRESS;
use ore_stake_api::consts::ONE_DAY;
use steel_fuzz::solana_sdk::clock::Clock;
use steel_fuzz::solana_sdk::instruction::{AccountMeta, Instruction, InstructionError};
use steel_fuzz::solana_sdk::pubkey::Pubkey;
use steel_fuzz::solana_sdk::signature::Keypair;
use steel_fuzz::solana_sdk::signer::Signer;
use steel_fuzz::{
    assert_all_rejected, instruction_error, AdversarialKind, AdversarialMutation, AdversarialSuite,
    FuzzEnv, PdaTarget, TxOutcome,
};

fn deposit_ix(signer: &Keypair, payer: &Keypair, amount: u64) -> Instruction {
    ore_stake_api::sdk::deposit(signer.pubkey(), payer.pubkey(), amount, 0, 0)
}

fn setup_with_stake() -> (Harness, Keypair) {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let ix = deposit_ix(&staker, &payer, 100_000);
    let outcome = h.env.execute_instruction(ix, &[&staker]);
    assert!(
        outcome.is_ok(),
        "seed deposit failed: {:?}",
        outcome.as_ref().err()
    );
    (h, staker)
}

fn setup_two_stakers() -> (Harness, Keypair, Keypair) {
    let mut h = Harness::new(2, 1_000_000, 5_000_000);
    let a = h.stakers[0].insecure_clone();
    let b = h.stakers[1].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    for staker in [&a, &b] {
        let ix = deposit_ix(staker, &payer, 100_000);
        assert!(
            h.env.execute_instruction(ix, &[staker]).is_ok(),
            "seed deposit failed"
        );
    }
    (h, a, b)
}

fn assert_rejected_exact(
    env: &mut FuzzEnv,
    mutation: &AdversarialMutation,
    signers: &[&Keypair],
    expected: InstructionError,
) {
    let originals: Vec<_> = mutation
        .account_overrides
        .iter()
        .map(|(pubkey, _)| (*pubkey, env.get_account(pubkey)))
        .collect();
    for (pubkey, account) in &mutation.account_overrides {
        env.set_account(*pubkey, account.clone());
    }
    let mut extra: Vec<&Keypair> = mutation.extra_signers.iter().collect();
    let mut all = signers.to_vec();
    all.append(&mut extra);
    let outcome = env.execute_instruction(mutation.instruction.clone(), &all);
    for (pubkey, original) in originals {
        match original {
            Some(account) => env.set_account(pubkey, account),
            None => env.set_account(pubkey, FuzzEnv::closed_account()),
        }
    }
    assert!(
        outcome.is_err(),
        "{} should reject, got ok",
        mutation.label()
    );
    let actual = instruction_error(&outcome);
    assert_eq!(
        actual.as_ref(),
        Some(&expected),
        "{} returned {:?}, expected {:?}",
        mutation.label(),
        actual,
        expected
    );
}

fn assert_ix_error(outcome: &TxOutcome, expected: InstructionError, label: &str) {
    assert!(outcome.is_err(), "{label} should reject, got ok");
    let actual = instruction_error(outcome);
    assert_eq!(
        actual.as_ref(),
        Some(&expected),
        "{label} returned {actual:?}, expected {expected:?}"
    );
}

fn replace_account(ix: &Instruction, index: usize, pubkey: Pubkey) -> Instruction {
    let mut ix = ix.clone();
    let meta = &mut ix.accounts[index];
    *meta = if meta.is_writable {
        AccountMeta::new(pubkey, meta.is_signer)
    } else {
        AccountMeta::new_readonly(pubkey, meta.is_signer)
    };
    ix
}

fn assert_has_seeds_pda_suite(
    env: &mut FuzzEnv,
    ix: &Instruction,
    authority: &Keypair,
    index: usize,
    missing_writable_error: InstructionError,
) {
    let target = PdaTarget {
        account_index: index,
        program_id: ore_stake_api::ID,
        seeds_prefix: stake_seeds(&authority.pubkey()),
    };
    let cases = AdversarialSuite::for_pda(env, ix, &target);
    assert!(!cases.is_empty(), "expected stake PDA adversarial cases");

    let (writable_cases, other_cases): (Vec<_>, Vec<_>) = cases
        .into_iter()
        .partition(|c| c.kind == AdversarialKind::MissingWritable);

    assert_all_rejected(env, &other_cases, &[authority])
        .expect("stake PDA adversarial cases must fail with Steel-expected errors");

    for case in &writable_cases {
        assert_rejected_exact(env, case, &[authority], missing_writable_error.clone());
    }
}

fn assert_has_address_pda_attacks(
    env: &mut FuzzEnv,
    ix: &Instruction,
    account_index: usize,
    seeds_prefix: Vec<Vec<u8>>,
    signers: &[&Keypair],
    missing_writable_error: InstructionError,
) {
    let target = PdaTarget {
        account_index,
        program_id: ore_stake_api::ID,
        seeds_prefix,
    };
    if let Some(on_curve) = AdversarialSuite::on_curve_for_pda(env, ix, account_index) {
        assert_rejected_exact(
            env,
            &on_curve,
            signers,
            InstructionError::InvalidAccountData,
        );
    }
    if let Some(bump) = AdversarialSuite::non_canonical_bump(env, ix, &target) {
        assert_rejected_exact(env, &bump, signers, InstructionError::InvalidAccountData);
    }
    if let Some(owner) = AdversarialSuite::wrong_owner(env, ix, account_index) {
        assert_all_rejected(env, &[owner], signers).unwrap();
    }
    if let Some(uninit) = AdversarialSuite::uninitialized(env, ix, account_index) {
        assert_all_rejected(env, &[uninit], signers).unwrap();
    }
    if ix.accounts[account_index].is_writable {
        let missing = AdversarialSuite::missing_writable(ix, account_index);
        assert_rejected_exact(env, &missing, signers, missing_writable_error);
    }
}

#[test]
fn loads_real_program_and_accepts_valid_deposit() {
    let (h, staker) = setup_with_stake();
    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    assert_eq!(stake.balance, 100_000);
    assert_eq!(h.treasury().total_staked, 100_000);
}

#[test]
fn deposit_adversarial_account_validation() {
    let (mut h, staker) = setup_with_stake();
    let payer = h.env.payer().insecure_clone();
    let ix = deposit_ix(&staker, &payer, 1_000);

    // Deposit calls stake.is_writable() — steel 4.0.9 returns MissingRequiredSignature.
    assert_has_seeds_pda_suite(
        &mut h.env,
        &ix,
        &staker,
        4,
        InstructionError::MissingRequiredSignature,
    );
    assert_all_rejected(
        &mut h.env,
        &[AdversarialSuite::missing_signer(&ix, 0)],
        &[&staker],
    )
    .unwrap();
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        6,
        treasury_seeds(),
        &[&staker],
        InstructionError::ReadonlyDataModified,
    );
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        7,
        vesting_seeds(),
        &[&staker],
        InstructionError::ReadonlyDataModified,
    );

    let dup = AdversarialSuite::duplicate_mutable(&ix, 6, 7);
    assert_rejected_exact(
        &mut h.env,
        &dup,
        &[&staker],
        InstructionError::InvalidAccountData,
    );
}

#[test]
fn withdraw_adversarial_account_validation() {
    let (mut h, staker) = setup_with_stake();
    let ix = ore_stake_api::sdk::withdraw(staker.pubkey(), 1_000);

    assert_has_seeds_pda_suite(
        &mut h.env,
        &ix,
        &staker,
        3,
        InstructionError::ReadonlyDataModified,
    );
    assert_all_rejected(
        &mut h.env,
        &[AdversarialSuite::missing_signer(&ix, 0)],
        &[&staker],
    )
    .unwrap();
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        5,
        treasury_seeds(),
        &[&staker],
        InstructionError::ReadonlyDataModified,
    );
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        6,
        vesting_seeds(),
        &[&staker],
        InstructionError::ReadonlyDataModified,
    );
}

#[test]
fn claim_adversarial_account_validation() {
    let (mut h, staker) = setup_with_stake();
    let distributor = h.distributor.insecure_clone();
    let dist = ore_stake_api::sdk::distribute(distributor.pubkey(), 50_000);
    assert!(h.env.execute_instruction(dist, &[&distributor]).is_ok());

    let mut clock: Clock = h.env.clock();
    clock.unix_timestamp = clock.unix_timestamp.saturating_add(ONE_DAY);
    h.env.set_clock(clock);

    let ix = ore_stake_api::sdk::claim(staker.pubkey(), u64::MAX);
    assert_has_seeds_pda_suite(
        &mut h.env,
        &ix,
        &staker,
        3,
        InstructionError::ReadonlyDataModified,
    );
    assert_all_rejected(
        &mut h.env,
        &[AdversarialSuite::missing_signer(&ix, 0)],
        &[&staker],
    )
    .unwrap();
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        4,
        treasury_seeds(),
        &[&staker],
        InstructionError::ReadonlyDataModified,
    );
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        6,
        vesting_seeds(),
        &[&staker],
        InstructionError::ReadonlyDataModified,
    );
}

#[test]
fn compound_adversarial_account_validation() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    let compounder = common::fund_keypair(&mut h.env);

    let deposit =
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), 100_000, 10_000, 50_000);
    assert!(h.env.execute_instruction(deposit, &[&staker]).is_ok());

    let distributor = h.distributor.insecure_clone();
    let dist = ore_stake_api::sdk::distribute(distributor.pubkey(), 50_000);
    assert!(h.env.execute_instruction(dist, &[&distributor]).is_ok());

    let mut clock: Clock = h.env.clock();
    clock.unix_timestamp = clock.unix_timestamp.saturating_add(ONE_DAY + 1);
    h.env.set_clock(clock);

    let ix = ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey());
    if let Some(owner) = AdversarialSuite::wrong_owner(&h.env, &ix, 2) {
        assert_all_rejected(&mut h.env, &[owner], &[&compounder]).unwrap();
    }
    if let Some(uninit) = AdversarialSuite::uninitialized(&h.env, &ix, 2) {
        assert_all_rejected(&mut h.env, &[uninit], &[&compounder]).unwrap();
    }
    assert_all_rejected(
        &mut h.env,
        &[AdversarialSuite::missing_signer(&ix, 0)],
        &[&compounder],
    )
    .unwrap();
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        4,
        treasury_seeds(),
        &[&compounder],
        InstructionError::ReadonlyDataModified,
    );
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        6,
        vesting_seeds(),
        &[&compounder],
        InstructionError::ReadonlyDataModified,
    );
}

#[test]
fn close_adversarial_account_validation() {
    let (mut h, staker) = setup_with_stake();
    let withdraw = ore_stake_api::sdk::withdraw(staker.pubkey(), u64::MAX);
    assert!(h.env.execute_instruction(withdraw, &[&staker]).is_ok());

    let ix = ore_stake_api::sdk::close(staker.pubkey());
    assert_has_seeds_pda_suite(
        &mut h.env,
        &ix,
        &staker,
        3,
        InstructionError::ReadonlyLamportChange,
    );
    assert_all_rejected(
        &mut h.env,
        &[AdversarialSuite::missing_signer(&ix, 0)],
        &[&staker],
    )
    .unwrap();
}

#[test]
fn distribute_adversarial_account_validation() {
    let (mut h, _staker) = setup_with_stake();
    let distributor = h.distributor.insecure_clone();
    let ix = ore_stake_api::sdk::distribute(distributor.pubkey(), 1_000);

    assert_all_rejected(
        &mut h.env,
        &[AdversarialSuite::missing_signer(&ix, 0)],
        &[&distributor],
    )
    .unwrap();
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        3,
        treasury_seeds(),
        &[&distributor],
        InstructionError::ReadonlyDataModified,
    );
    assert_has_address_pda_attacks(
        &mut h.env,
        &ix,
        5,
        vesting_seeds(),
        &[&distributor],
        InstructionError::ReadonlyDataModified,
    );

    let dup = AdversarialSuite::duplicate_mutable(&ix, 3, 5);
    assert_rejected_exact(
        &mut h.env,
        &dup,
        &[&distributor],
        InstructionError::InvalidAccountData,
    );
}

#[test]
fn init_adversarial_account_validation() {
    let mut env = FuzzEnv::new();
    common::deploy_ore_stake(&mut env);
    let mint_authority = env.payer().insecure_clone();
    common::install_ore_mint(&mut env, &mint_authority.pubkey());

    let init = ore_stake_api::sdk::init(mint_authority.pubkey());
    assert!(env.execute_instruction(init.clone(), &[]).is_ok());

    // Missing-signer against the fee payer is ineffective: Solana still marks
    // fee-payer accounts as signers. Use a distinct authority key.
    let other = Keypair::new();
    assert!(env
        .airdrop(
            &other.pubkey(),
            steel_fuzz::solana_sdk::native_token::LAMPORTS_PER_SOL
        )
        .is_ok());
    let init_other = ore_stake_api::sdk::init(other.pubkey());
    assert_all_rejected(
        &mut env,
        &[AdversarialSuite::missing_signer(&init_other, 0)],
        &[&other],
    )
    .unwrap();

    // Init calls is_writable() on treasury/vesting (steel 4.0.9 error code).
    assert_has_address_pda_attacks(
        &mut env,
        &init,
        2,
        treasury_seeds(),
        &[],
        InstructionError::MissingRequiredSignature,
    );
    assert_has_address_pda_attacks(
        &mut env,
        &init,
        4,
        vesting_seeds(),
        &[],
        InstructionError::MissingRequiredSignature,
    );
}

#[test]
fn cross_user_stake_pda_swap_rejects_with_invalid_seeds() {
    let (mut h, a, b) = setup_two_stakers();
    let payer = h.env.payer().insecure_clone();
    let b_stake = ore_stake_api::state::stake_pda(b.pubkey()).0;

    // Deposit: stake account index 4.
    let deposit = replace_account(&deposit_ix(&a, &payer, 1_000), 4, b_stake);
    assert_ix_error(
        &h.env.execute_instruction(deposit, &[&a]),
        InstructionError::InvalidSeeds,
        "deposit with B stake PDA",
    );

    // Withdraw: stake account index 3.
    let withdraw = replace_account(&ore_stake_api::sdk::withdraw(a.pubkey(), 1_000), 3, b_stake);
    assert_ix_error(
        &h.env.execute_instruction(withdraw, &[&a]),
        InstructionError::InvalidSeeds,
        "withdraw with B stake PDA",
    );

    // Claim: stake account index 3.
    let claim = replace_account(&ore_stake_api::sdk::claim(a.pubkey(), 1_000), 3, b_stake);
    assert_ix_error(
        &h.env.execute_instruction(claim, &[&a]),
        InstructionError::InvalidSeeds,
        "claim with B stake PDA",
    );

    // Close requires empty stake; withdraw A first so Close would otherwise be valid.
    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::withdraw(a.pubkey(), u64::MAX), &[&a])
        .is_ok());
    let close = replace_account(&ore_stake_api::sdk::close(a.pubkey()), 3, b_stake);
    assert_ix_error(
        &h.env.execute_instruction(close, &[&a]),
        InstructionError::InvalidSeeds,
        "close with B stake PDA",
    );
}

#[test]
fn cross_user_recipient_ata_rejects_with_invalid_account_data() {
    // as_associated_token_account → has_address → InvalidAccountData when the
    // recipient ATA is not the signer's.
    let (mut h, a, b) = setup_two_stakers();
    let b_ata =
        spl_associated_token_account::get_associated_token_address(&b.pubkey(), &MINT_ADDRESS);

    let withdraw = replace_account(&ore_stake_api::sdk::withdraw(a.pubkey(), 1_000), 2, b_ata);
    assert_ix_error(
        &h.env.execute_instruction(withdraw, &[&a]),
        InstructionError::InvalidAccountData,
        "withdraw to B ATA",
    );

    let claim = replace_account(&ore_stake_api::sdk::claim(a.pubkey(), 1_000), 2, b_ata);
    assert_ix_error(
        &h.env.execute_instruction(claim, &[&a]),
        InstructionError::InvalidAccountData,
        "claim to B ATA",
    );
}

#[test]
fn log_adversarial_account_validation() {
    let (mut h, _staker) = setup_with_stake();
    let treasury = ore_stake_api::state::treasury_pda().0;

    // Treasury PDA in the account list with signer flag stripped (PDA cannot
    // sign; requiring it as a tx signer would fail before the program runs).
    let log_ix = ore_stake_api::sdk::log(treasury, b"fuzz");
    let missing = AdversarialSuite::missing_signer(&log_ix, 0);
    assert_rejected_exact(
        &mut h.env,
        &missing,
        &[],
        InstructionError::MissingRequiredSignature,
    );

    // Funded keypair signs but fails has_address(treasury).
    let impostor = common::fund_keypair(&mut h.env);
    let wrong_addr = ore_stake_api::sdk::log(impostor.pubkey(), b"fuzz");
    assert_ix_error(
        &h.env.execute_instruction(wrong_addr, &[&impostor]),
        InstructionError::InvalidAccountData,
        "log with non-treasury signer",
    );
}

#[test]
fn steel_is_writable_error_code_mismatch_is_documented() {
    // FINDING: crates.io steel 4.0.9 returns MissingRequiredSignature from
    // is_writable; steel-fuzz expects Immutable.
    let (mut h, staker) = setup_with_stake();
    let payer = h.env.payer().insecure_clone();
    let ix = deposit_ix(&staker, &payer, 1_000);
    let mutation = AdversarialSuite::missing_writable(&ix, 4);
    assert_eq!(
        mutation.kind.expected_error(),
        Some(InstructionError::Immutable)
    );
    assert_rejected_exact(
        &mut h.env,
        &mutation,
        &[&staker],
        InstructionError::MissingRequiredSignature,
    );
}
