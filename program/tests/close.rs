//! Close lifecycle: refusals, donated-token recovery, rent refund, reopen.

mod common;

use common::{
    assert_ix_error, check_invariants, lamports, mint_ore_to, stake_tokens_address, warp_forward,
    Harness,
};
use ore_stake_api::consts::ONE_HOUR;
use steel::Numeric;
use steel_fuzz::solana_sdk::instruction::InstructionError;
use steel_fuzz::solana_sdk::signer::Signer;

fn deposit(h: &mut Harness, staker: &steel_fuzz::solana_sdk::signature::Keypair, amount: u64) {
    let payer = h.env.payer().insecure_clone();
    let ix = ore_stake_api::sdk::deposit(staker.pubkey(), payer.pubkey(), amount, 0, 0);
    assert!(
        h.env.execute_instruction(ix, &[staker]).is_ok(),
        "deposit failed"
    );
}

#[test]
fn close_refused_when_balance_or_rewards_nonzero() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    deposit(&mut h, &staker, 100_000);

    assert_ix_error(
        &h.env
            .execute_instruction(ore_stake_api::sdk::close(staker.pubkey()), &[&staker]),
        InstructionError::InvalidAccountData,
        "close with balance > 0",
    );

    let distributor = h.distributor.insecure_clone();
    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::distribute(distributor.pubkey(), 40_000),
            &[&distributor]
        )
        .is_ok());
    warp_forward(&mut h.env, ONE_HOUR);

    // Withdraw principal; vested rewards remain on the stake account.
    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::withdraw(staker.pubkey(), u64::MAX),
            &[&staker]
        )
        .is_ok());
    let stake = h.stake_of(&staker.pubkey()).expect("stake");
    assert_eq!(stake.balance, 0);
    assert!(
        stake.rewards > 0,
        "expected accrued rewards after full vest"
    );

    assert_ix_error(
        &h.env
            .execute_instruction(ore_stake_api::sdk::close(staker.pubkey()), &[&staker]),
        InstructionError::InvalidAccountData,
        "close with rewards > 0",
    );
}

#[test]
fn close_returns_donated_tokens_and_refunds_rent() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let mint_authority = h.mint_authority.insecure_clone();
    deposit(&mut h, &staker, 50_000);

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::withdraw(staker.pubkey(), u64::MAX),
            &[&staker]
        )
        .is_ok());
    assert_eq!(h.stake_of(&staker.pubkey()).unwrap().balance, 0);
    assert_eq!(h.stake_of(&staker.pubkey()).unwrap().rewards, 0);

    let stake_addr = ore_stake_api::state::stake_pda(staker.pubkey()).0;
    let stake_tokens = stake_tokens_address(&staker.pubkey());
    let recipient = common::ensure_ata(&mut h.env, &staker.pubkey());

    // Donate ORE directly into the stake ATA (above tracked balance).
    const DONATION: u64 = 12_345;
    mint_ore_to(&mut h.env, &mint_authority, &stake_tokens, DONATION);
    assert_eq!(common::token_amount(&h.env, &stake_tokens), DONATION);

    let recipient_before = common::token_amount(&h.env, &recipient);
    let signer_before = lamports(&h.env, &staker.pubkey());
    let stake_lamports = lamports(&h.env, &stake_addr);
    let stake_token_lamports = lamports(&h.env, &stake_tokens);

    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::close(staker.pubkey()), &[&staker])
        .is_ok());

    assert!(h.stake_of(&staker.pubkey()).is_none());
    assert_eq!(
        common::token_amount(&h.env, &recipient),
        recipient_before + DONATION
    );
    // LiteSVM charges a signature fee; stake + stake-token lamports still refund to signer.
    let gained = lamports(&h.env, &staker.pubkey()).saturating_sub(signer_before);
    assert!(
        gained + 10_000 >= stake_lamports + stake_token_lamports,
        "expected rent refund ≈ {}+{}, gained {gained} (fee allowance 10k)",
        stake_lamports,
        stake_token_lamports
    );
}

#[test]
fn deposit_withdraw_close_deposit_reopen_cycle() {
    let mut h = Harness::new(1, 1_000_000, 5_000_000);
    let staker = h.stakers[0].insecure_clone();
    let authorities = [staker.pubkey()];
    let mut rf = Numeric::ZERO;

    deposit(&mut h, &staker, 80_000);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.stake_of(&staker.pubkey()).unwrap().balance, 80_000);

    assert!(h
        .env
        .execute_instruction(
            ore_stake_api::sdk::withdraw(staker.pubkey(), u64::MAX),
            &[&staker]
        )
        .is_ok());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    assert_eq!(h.treasury().total_staked, 0);

    assert!(h
        .env
        .execute_instruction(ore_stake_api::sdk::close(staker.pubkey()), &[&staker])
        .is_ok());
    assert!(h.stake_of(&staker.pubkey()).is_none());
    rf = check_invariants(&h.env, &authorities, rf).unwrap();

    deposit(&mut h, &staker, 25_000);
    rf = check_invariants(&h.env, &authorities, rf).unwrap();
    let stake = h.stake_of(&staker.pubkey()).expect("reopened stake");
    assert_eq!(stake.balance, 25_000);
    assert_eq!(stake.rewards, 0);
    assert_eq!(h.treasury().total_staked, 25_000);
    assert_eq!(rf, h.treasury().rewards_factor);
}
