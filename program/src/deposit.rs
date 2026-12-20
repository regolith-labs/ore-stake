use ore_mint_api::consts::MINT_ADDRESS;
use ore_stake_api::prelude::*;
use steel::*;

/// Deposits ORE into the staking contract.
pub fn process_deposit(accounts: &[AccountInfo<'_>], data: &[u8]) -> ProgramResult {
    // Parse data.
    let args = Deposit::try_from_bytes(data)?;
    let amount = u64::from_le_bytes(args.amount);
    let compound_fee = u64::from_le_bytes(args.compound_fee);
    let compound_fee_deposit = u64::from_le_bytes(args.compound_fee_deposit);

    // Load accounts.
    let clock = Clock::get()?;
    let [signer_info, payer_info, mint_info, sender_info, stake_info, stake_tokens_info, treasury_info, vesting_info, system_program, token_program, associated_token_program, ore_stake_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    signer_info.is_signer()?;
    payer_info.is_signer()?;
    mint_info.has_address(&MINT_ADDRESS)?.as_mint()?;
    let sender = sender_info
        .is_writable()?
        .as_associated_token_account(&signer_info.key, &MINT_ADDRESS)?;
    stake_info
        .is_writable()?
        .has_seeds(&[STAKE, &signer_info.key.to_bytes()], &ore_stake_api::ID)?;
    let treasury = treasury_info
        .has_address(&treasury_pda().0)?
        .as_account_mut::<Treasury>(&ore_stake_api::ID)?;
    let vesting = vesting_info
        .has_address(&vesting_pda().0)?
        .as_account_mut::<Vesting>(&ore_stake_api::ID)?;
    system_program.is_program(&system_program::ID)?;
    token_program.is_program(&spl_token::ID)?;
    associated_token_program.is_program(&spl_associated_token_account::ID)?;
    ore_stake_program.is_program(&ore_stake_api::ID)?;

    // Open stake account.
    let stake = if stake_info.data_is_empty() {
        create_program_account::<Stake>(
            stake_info,
            system_program,
            &payer_info,
            &ore_stake_api::ID,
            &[STAKE, &signer_info.key.to_bytes()],
        )?;
        let stake = stake_info.as_account_mut::<Stake>(&ore_stake_api::ID)?;
        stake.authority = *signer_info.key;
        stake.balance = 0;
        stake.compound_fee_reserve = 0;
        stake.last_claim_at = clock.unix_timestamp;
        stake.last_deposit_at = clock.unix_timestamp;
        stake.last_withdraw_at = clock.unix_timestamp;
        stake.rewards_factor = treasury.rewards_factor;
        stake.rewards = 0;
        stake.lifetime_rewards = 0;
        stake
    } else {
        stake_info
            .as_account_mut::<Stake>(&ore_stake_api::ID)?
            .assert_mut(|s| s.authority == *signer_info.key)?
    };

    // Create stake tokens account.
    if stake_tokens_info.data_is_empty() {
        create_associated_token_account(
            payer_info,
            stake_info,
            stake_tokens_info,
            mint_info,
            system_program,
            token_program,
            associated_token_program,
        )?;
    } else {
        stake_tokens_info.as_associated_token_account(stake_info.key, mint_info.key)?;
    }

    // Deposit into stake account.
    let amount = stake.deposit(amount, &clock, treasury, &sender, vesting)?;

    // Transfer ORE to stake token account.
    transfer(
        signer_info,
        sender_info,
        stake_tokens_info,
        token_program,
        amount,
    )?;

    // Transfer SOL to the stake account for compound fee.
    stake.compound_fee = compound_fee;
    stake.compound_fee_reserve += compound_fee_deposit;
    stake_info.collect(compound_fee_deposit, &payer_info)?;

    // Safety check.
    let stake_tokens =
        stake_tokens_info.as_associated_token_account(stake_info.key, mint_info.key)?;
    if stake_tokens.amount() < stake.balance {
        return Err(OreStakeError::InsufficientReserves.into());
    }

    // Log event.
    program_log(
        &[treasury_info.clone()],
        DepositEvent {
            disc: OreStakeEvent::Deposit as u64,
            authority: *signer_info.key,
            amount,
            ts: clock.unix_timestamp,
        }
        .to_bytes(),
    )?;

    Ok(())
}
