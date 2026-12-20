//! Wrong mint, token program, and token-account substitutions.

mod common;

use common::{
    assert_ix_error, fund_keypair, install_dummy_mint, replace_account, stake_tokens_address,
    Harness,
};
use ore_mint_api::consts::MINT_ADDRESS;
use steel_fuzz::solana_sdk::instruction::InstructionError;
use steel_fuzz::solana_sdk::pubkey::Pubkey;
use steel_fuzz::solana_sdk::signature::Keypair;
use steel_fuzz::solana_sdk::signer::Signer;
use steel_fuzz::solana_sdk::system_program;

fn setup_staked() -> (Harness, Keypair) {
    let mut h = Harness::new(2, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let payer = h.env.payer().insecure_clone();
    h.exec_ok(
        ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), 100_000, 0, 0),
        &[&staker],
    );
    (h, staker)
}

#[test]
fn wrong_mint_rejected_across_instructions() {
    let (mut h, staker) = setup_staked();
    let distributor = h.distributor.insecure_clone();
    let compounder = fund_keypair(&mut h.env);
    let fake_mint = Pubkey::new_unique();
    install_dummy_mint(&mut h.env, &fake_mint);

    let deposit = replace_account(
        &ore_stake_api::sdk::deposit(staker.pubkey(), h.env.payer_pubkey(), 1_000, 0, 0),
        2,
        fake_mint,
    );
    assert_ix_error(
        &h.env.execute_instruction(deposit, &[&staker]),
        InstructionError::InvalidAccountData,
        "deposit wrong mint",
    );

    let withdraw = replace_account(
        &ore_stake_api::sdk::withdraw(staker.pubkey(), 1_000),
        1,
        fake_mint,
    );
    assert_ix_error(
        &h.env.execute_instruction(withdraw, &[&staker]),
        InstructionError::InvalidAccountData,
        "withdraw wrong mint",
    );

    let claim = replace_account(
        &ore_stake_api::sdk::claim(staker.pubkey(), 1_000),
        1,
        fake_mint,
    );
    assert_ix_error(
        &h.env.execute_instruction(claim, &[&staker]),
        InstructionError::InvalidAccountData,
        "claim wrong mint",
    );

    let compound = replace_account(
        &ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey()),
        1,
        fake_mint,
    );
    assert_ix_error(
        &h.env.execute_instruction(compound, &[&compounder]),
        InstructionError::InvalidAccountData,
        "compound wrong mint",
    );

    h.exec_ok(
        ore_stake_api::sdk::withdraw(staker.pubkey(), u64::MAX),
        &[&staker],
    );
    let close = replace_account(&ore_stake_api::sdk::close(staker.pubkey()), 1, fake_mint);
    assert_ix_error(
        &h.env.execute_instruction(close, &[&staker]),
        InstructionError::InvalidAccountData,
        "close wrong mint",
    );

    let dist = replace_account(
        &ore_stake_api::sdk::distribute(distributor.pubkey(), 1_000),
        2,
        fake_mint,
    );
    assert_ix_error(
        &h.env.execute_instruction(dist, &[&distributor]),
        InstructionError::InvalidAccountData,
        "distribute wrong mint",
    );
}

#[test]
fn wrong_token_program_rejected_across_instructions() {
    let (mut h, staker) = setup_staked();
    let distributor = h.distributor.insecure_clone();
    let compounder = fund_keypair(&mut h.env);
    let wrong = system_program::id();

    let deposit = replace_account(
        &ore_stake_api::sdk::deposit(staker.pubkey(), h.env.payer_pubkey(), 1_000, 0, 0),
        9,
        wrong,
    );
    assert_ix_error(
        &h.env.execute_instruction(deposit, &[&staker]),
        InstructionError::InvalidAccountData,
        "deposit wrong token program",
    );

    let withdraw = replace_account(
        &ore_stake_api::sdk::withdraw(staker.pubkey(), 1_000),
        8,
        wrong,
    );
    assert_ix_error(
        &h.env.execute_instruction(withdraw, &[&staker]),
        InstructionError::InvalidAccountData,
        "withdraw wrong token program",
    );

    let claim = replace_account(&ore_stake_api::sdk::claim(staker.pubkey(), 1_000), 8, wrong);
    assert_ix_error(
        &h.env.execute_instruction(claim, &[&staker]),
        InstructionError::InvalidAccountData,
        "claim wrong token program",
    );

    let compound = replace_account(
        &ore_stake_api::sdk::compound(compounder.pubkey(), staker.pubkey()),
        8,
        wrong,
    );
    assert_ix_error(
        &h.env.execute_instruction(compound, &[&compounder]),
        InstructionError::InvalidAccountData,
        "compound wrong token program",
    );

    let dist = replace_account(
        &ore_stake_api::sdk::distribute(distributor.pubkey(), 1_000),
        6,
        wrong,
    );
    assert_ix_error(
        &h.env.execute_instruction(dist, &[&distributor]),
        InstructionError::InvalidAccountData,
        "distribute wrong token program",
    );

    h.exec_ok(
        ore_stake_api::sdk::withdraw(staker.pubkey(), u64::MAX),
        &[&staker],
    );
    let close = replace_account(&ore_stake_api::sdk::close(staker.pubkey()), 6, wrong);
    assert_ix_error(
        &h.env.execute_instruction(close, &[&staker]),
        InstructionError::InvalidAccountData,
        "close wrong token program",
    );
}

#[test]
fn wrong_token_accounts_rejected() {
    let (mut h, staker) = setup_staked();
    let other = h.stakers[1].insecure_clone();
    let distributor = h.distributor.insecure_clone();
    let other_ata =
        spl_associated_token_account::get_associated_token_address(&other.pubkey(), &MINT_ADDRESS);
    let staker_ata =
        spl_associated_token_account::get_associated_token_address(&staker.pubkey(), &MINT_ADDRESS);
    let stake_tokens = stake_tokens_address(&staker.pubkey());

    let deposit = replace_account(
        &ore_stake_api::sdk::deposit(staker.pubkey(), h.env.payer_pubkey(), 1_000, 0, 0),
        3,
        other_ata,
    );
    assert_ix_error(
        &h.env.execute_instruction(deposit, &[&staker]),
        InstructionError::InvalidAccountData,
        "deposit wrong sender ATA",
    );

    let withdraw = replace_account(
        &ore_stake_api::sdk::withdraw(staker.pubkey(), 1_000),
        4,
        staker_ata,
    );
    assert_ix_error(
        &h.env.execute_instruction(withdraw, &[&staker]),
        InstructionError::InvalidAccountData,
        "withdraw wrong stake tokens",
    );

    let claim = replace_account(
        &ore_stake_api::sdk::claim(staker.pubkey(), 1_000),
        5,
        staker_ata,
    );
    assert_ix_error(
        &h.env.execute_instruction(claim, &[&staker]),
        InstructionError::InvalidAccountData,
        "claim wrong treasury tokens",
    );

    let dist = replace_account(
        &ore_stake_api::sdk::distribute(distributor.pubkey(), 1_000),
        4,
        stake_tokens,
    );
    assert_ix_error(
        &h.env.execute_instruction(dist, &[&distributor]),
        InstructionError::InvalidAccountData,
        "distribute wrong treasury tokens",
    );

    let dist_sender = replace_account(
        &ore_stake_api::sdk::distribute(distributor.pubkey(), 1_000),
        1,
        staker_ata,
    );
    assert_ix_error(
        &h.env.execute_instruction(dist_sender, &[&distributor]),
        InstructionError::InvalidAccountData,
        "distribute wrong sender ATA",
    );
}
