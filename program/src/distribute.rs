use ore_mint_api::consts::MINT_ADDRESS;
use ore_stake_api::prelude::*;
use steel::*;

/// Distributes ORE from the sender to stakers.
pub fn process_distribute(accounts: &[AccountInfo<'_>], data: &[u8]) -> ProgramResult {
    // Parse data.
    let args = Distribute::try_from_bytes(data)?;
    let amount = u64::from_le_bytes(args.amount);
    if amount == 0 {
        return Ok(());
    }

    // Load accounts.
    let clock = Clock::get()?;
    let now = clock.unix_timestamp;
    let [signer_info, sender_info, ore_mint_info, treasury_info, treasury_tokens_info, vesting_info, token_program, ore_stake_program] =
        accounts
    else {
        return Err(ProgramError::NotEnoughAccountKeys);
    };
    signer_info.is_signer()?;
    sender_info
        .is_writable()?
        .as_associated_token_account(&signer_info.key, &MINT_ADDRESS)?
        .assert(|s| s.amount() >= amount)?;
    ore_mint_info.has_address(&MINT_ADDRESS)?.as_mint()?;
    let treasury = treasury_info
        .has_address(&treasury_pda().0)?
        .as_account_mut::<Treasury>(&ore_stake_api::ID)?;
    let vesting = vesting_info
        .has_address(&vesting_pda().0)?
        .as_account_mut::<Vesting>(&ore_stake_api::ID)?;
    treasury_tokens_info
        .is_writable()?
        .as_associated_token_account(&treasury_info.key, &MINT_ADDRESS)?;
    token_program.is_program(&spl_token::ID)?;
    ore_stake_program.is_program(&ore_stake_api::ID)?;

    // Update vesting schedule.
    if !vesting.distribute(amount, now, treasury)? {
        return Ok(());
    }

    // Transfer tokens to treasury for distribution to stakers
    transfer(
        signer_info,
        sender_info,
        treasury_tokens_info,
        token_program,
        amount,
    )?;

    // Log event.
    program_log(
        &[treasury_info.clone()],
        DistributeEvent {
            disc: OreStakeEvent::Distribute as u64,
            amount,
            total_staked: treasury.total_staked,
            ts: now,
        }
        .to_bytes(),
    )?;

    Ok(())
}
