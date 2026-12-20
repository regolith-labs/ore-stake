use serde::{Deserialize, Serialize};
use steel::*;

use crate::consts::ONE_DAY;
use crate::error::OreStakeError;
use crate::state::{stake_pda, Treasury, Vesting};

use super::OreAccount;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompoundOutcome {
    pub restaked: u64,
    pub fee_lamports: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Serialize, Deserialize)]
pub struct Stake {
    /// The authority of this staker account.
    pub authority: Pubkey,

    /// The balance of this stake account.
    pub balance: u64,

    /// The lamport fee to pay for auto-compounding bots.
    pub compound_fee: u64,

    /// The lamport reserve to pay auto-compounding fees.
    pub compound_fee_reserve: u64,

    /// The timestamp of last claim.
    pub last_claim_at: i64,

    /// The timestamp the last time this staker deposited.
    pub last_deposit_at: i64,

    /// The timestamp the last time this staker withdrew.
    pub last_withdraw_at: i64,

    /// The rewards factor last time rewards were updated on this stake account.
    pub rewards_factor: Numeric,

    /// The amount of ORE this staker can claim.
    pub rewards: u64,

    /// The total amount of ORE this staker has earned over its lifetime.
    pub lifetime_rewards: u64,
}

impl Stake {
    pub fn pda(&self) -> (Pubkey, u8) {
        stake_pda(self.authority)
    }

    pub fn new(authority: Pubkey, now: i64, treasury: &Treasury) -> Self {
        Self {
            authority,
            balance: 0,
            compound_fee: 0,
            compound_fee_reserve: 0,
            last_claim_at: now,
            last_deposit_at: now,
            last_withdraw_at: now,
            rewards_factor: treasury.rewards_factor,
            rewards: 0,
            lifetime_rewards: 0,
        }
    }

    pub fn can_close(&self) -> bool {
        self.balance == 0 && self.rewards == 0
    }

    pub fn reserves_ok(stake_token_balance: u64, balance: u64) -> bool {
        stake_token_balance >= balance
    }

    pub fn set_compound_fee(&mut self, fee: u64, fee_deposit: u64) -> Result<u64, ProgramError> {
        self.compound_fee = fee;
        self.compound_fee_reserve = self
            .compound_fee_reserve
            .checked_add(fee_deposit)
            .ok_or(OreStakeError::Overflow)?;
        Ok(fee_deposit)
    }

    pub fn fee_affordable(&self, lamports: u64, min_rent: u64) -> bool {
        match min_rent.checked_add(self.compound_fee) {
            Some(needed) => lamports >= needed,
            None => false,
        }
    }

    pub fn claim(
        &mut self,
        amount: u64,
        now: i64,
        treasury: &mut Treasury,
        vesting: &mut Vesting,
    ) -> Result<u64, ProgramError> {
        self.update_rewards(now, treasury, vesting)?;
        let amount = self.rewards.min(amount);
        if amount > 0 {
            self.rewards = self
                .rewards
                .checked_sub(amount)
                .ok_or(OreStakeError::Overflow)?;
            self.last_claim_at = now;
        }
        Ok(amount)
    }

    pub fn deposit(
        &mut self,
        amount: u64,
        now: i64,
        treasury: &mut Treasury,
        sender_balance: u64,
        vesting: &mut Vesting,
    ) -> Result<u64, ProgramError> {
        self.update_rewards(now, treasury, vesting)?;
        let amount = sender_balance.min(amount);
        if amount > 0 {
            self.balance = self
                .balance
                .checked_add(amount)
                .ok_or(OreStakeError::Overflow)?;
            self.last_deposit_at = now;
            treasury.total_staked = treasury
                .total_staked
                .checked_add(amount)
                .ok_or(OreStakeError::Overflow)?;
        }
        Ok(amount)
    }

    pub fn withdraw(
        &mut self,
        amount: u64,
        now: i64,
        treasury: &mut Treasury,
        vesting: &mut Vesting,
    ) -> Result<u64, ProgramError> {
        self.update_rewards(now, treasury, vesting)?;
        let amount = self.balance.min(amount);
        if amount > 0 {
            self.balance = self
                .balance
                .checked_sub(amount)
                .ok_or(OreStakeError::Overflow)?;
            self.last_withdraw_at = now;
            treasury.total_staked = treasury
                .total_staked
                .checked_sub(amount)
                .ok_or(OreStakeError::Overflow)?;
        }
        Ok(amount)
    }

    pub fn compound(
        &mut self,
        now: i64,
        treasury: &mut Treasury,
        vesting: &mut Vesting,
        treasury_tokens: u64,
    ) -> Result<CompoundOutcome, ProgramError> {
        if self.compound_fee == 0 {
            return Err(ProgramError::InvalidAccountData);
        }
        if self.compound_fee_reserve < self.compound_fee {
            return Err(ProgramError::InvalidAccountData);
        }
        let cooldown_end = self
            .last_claim_at
            .checked_add(ONE_DAY)
            .ok_or(OreStakeError::Overflow)?;
        if cooldown_end >= now {
            return Err(ProgramError::InvalidAccountData);
        }

        let amount = self.claim(u64::MAX, now, treasury, vesting)?;
        if amount == 0 {
            return Ok(CompoundOutcome {
                restaked: 0,
                fee_lamports: 0,
            });
        }

        let restaked = self.deposit(amount, now, treasury, treasury_tokens, vesting)?;
        let fee_lamports = self.compound_fee;
        self.compound_fee_reserve = self
            .compound_fee_reserve
            .checked_sub(fee_lamports)
            .ok_or(OreStakeError::Overflow)?;

        Ok(CompoundOutcome {
            restaked,
            fee_lamports,
        })
    }

    pub fn update_rewards(
        &mut self,
        now: i64,
        treasury: &mut Treasury,
        vesting: &mut Vesting,
    ) -> Result<(), ProgramError> {
        vesting.vest(now, treasury)?;

        if treasury.rewards_factor > self.rewards_factor {
            let accumulated_rewards = treasury.rewards_factor - self.rewards_factor;
            let personal_rewards = accumulated_rewards * Numeric::from_u64(self.balance);
            self.rewards = self
                .rewards
                .checked_add(personal_rewards.to_u64())
                .ok_or(OreStakeError::Overflow)?;
            self.lifetime_rewards = self
                .lifetime_rewards
                .checked_add(personal_rewards.to_u64())
                .ok_or(OreStakeError::Overflow)?;
        }

        self.rewards_factor = treasury.rewards_factor;
        Ok(())
    }
}

account!(OreAccount, Stake);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::consts::ONE_HOUR;

    fn treasury(total_staked: u64) -> Treasury {
        Treasury {
            rewards_factor: Numeric::ZERO,
            total_staked,
        }
    }

    fn vesting_done() -> Vesting {
        Vesting {
            initial_amount: 0,
            vested_amount: 0,
            start_time: 0,
        }
    }

    fn new_stake(balance: u64) -> Stake {
        Stake {
            authority: Pubkey::default(),
            balance,
            compound_fee: 0,
            compound_fee_reserve: 0,
            last_claim_at: 0,
            last_deposit_at: 0,
            last_withdraw_at: 0,
            rewards_factor: Numeric::ZERO,
            rewards: 0,
            lifetime_rewards: 0,
        }
    }

    // -------------------------------------------------------
    // update_rewards
    // -------------------------------------------------------

    #[test]
    fn test_update_rewards_basic_accrual() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);

        t.rewards_factor = Numeric::from_fraction(1000, 100);

        s.update_rewards(100, &mut t, &mut v).unwrap();

        assert_eq!(s.rewards, 1000);
        assert_eq!(s.lifetime_rewards, 1000);
        assert_eq!(s.rewards_factor, t.rewards_factor);
    }

    #[test]
    fn test_update_rewards_zero_balance_earns_nothing() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(0);

        t.rewards_factor = Numeric::from_fraction(1000, 100);

        s.update_rewards(100, &mut t, &mut v).unwrap();

        assert_eq!(s.rewards, 0);
        assert_eq!(s.lifetime_rewards, 0);
    }

    #[test]
    fn test_update_rewards_no_double_counting() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);

        t.rewards_factor = Numeric::from_fraction(1000, 100);
        s.update_rewards(100, &mut t, &mut v).unwrap();
        assert_eq!(s.rewards, 1000);

        s.update_rewards(200, &mut t, &mut v).unwrap();
        assert_eq!(s.rewards, 1000);
        assert_eq!(s.lifetime_rewards, 1000);
    }

    #[test]
    fn test_update_rewards_proportional_to_balance() {
        let mut t = treasury(300);
        let mut v = vesting_done();

        let mut s1 = new_stake(100);
        let mut s2 = new_stake(200);

        t.rewards_factor = Numeric::from_fraction(3000, 300);

        s1.update_rewards(100, &mut t, &mut v).unwrap();
        s2.update_rewards(100, &mut t, &mut v).unwrap();

        assert_eq!(s1.rewards, 1000);
        assert_eq!(s2.rewards, 2000);
    }

    #[test]
    fn test_update_rewards_accumulates_across_distributions() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);

        t.rewards_factor = Numeric::from_fraction(500, 100);
        s.update_rewards(100, &mut t, &mut v).unwrap();
        assert_eq!(s.rewards, 500);

        t.rewards_factor += Numeric::from_fraction(300, 100);
        s.update_rewards(200, &mut t, &mut v).unwrap();
        assert_eq!(s.rewards, 800);
        assert_eq!(s.lifetime_rewards, 800);
    }

    #[test]
    fn test_update_rewards_with_live_vesting() {
        let mut t = treasury(100);
        let mut v = Vesting {
            initial_amount: 3600,
            vested_amount: 0,
            start_time: 0,
        };
        let mut s = new_stake(100);

        s.update_rewards(ONE_HOUR / 2, &mut t, &mut v).unwrap();

        assert_eq!(v.vested_amount, 1800);
        assert_eq!(s.rewards, 1800);
    }

    // -------------------------------------------------------
    // claim
    // -------------------------------------------------------

    #[test]
    fn test_claim_full_amount() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.rewards = 500;
        s.rewards_factor = t.rewards_factor;

        let claimed = s.claim(500, 1000, &mut t, &mut v).unwrap();
        assert_eq!(claimed, 500);
        assert_eq!(s.rewards, 0);
        assert_eq!(s.last_claim_at, 1000);
    }

    #[test]
    fn test_claim_partial_amount() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.rewards = 500;
        s.rewards_factor = t.rewards_factor;

        let claimed = s.claim(200, 1000, &mut t, &mut v).unwrap();
        assert_eq!(claimed, 200);
        assert_eq!(s.rewards, 300);
        assert_eq!(s.last_claim_at, 1000);
    }

    #[test]
    fn test_claim_clamped_to_rewards() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.rewards = 500;
        s.rewards_factor = t.rewards_factor;

        let claimed = s.claim(9999, 1000, &mut t, &mut v).unwrap();
        assert_eq!(claimed, 500);
        assert_eq!(s.rewards, 0);
    }

    #[test]
    fn test_claim_zero_no_timestamp_update() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.rewards = 0;
        s.rewards_factor = t.rewards_factor;
        s.last_claim_at = 42;

        let claimed = s.claim(u64::MAX, 1000, &mut t, &mut v).unwrap();
        assert_eq!(claimed, 0);
        assert_eq!(s.last_claim_at, 42);
    }

    // -------------------------------------------------------
    // withdraw
    // -------------------------------------------------------

    #[test]
    fn test_withdraw_full_balance() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.rewards_factor = t.rewards_factor;

        let withdrawn = s.withdraw(100, 1000, &mut t, &mut v).unwrap();
        assert_eq!(withdrawn, 100);
        assert_eq!(s.balance, 0);
        assert_eq!(t.total_staked, 0);
        assert_eq!(s.last_withdraw_at, 1000);
    }

    #[test]
    fn test_withdraw_partial() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.rewards_factor = t.rewards_factor;

        let withdrawn = s.withdraw(40, 1000, &mut t, &mut v).unwrap();
        assert_eq!(withdrawn, 40);
        assert_eq!(s.balance, 60);
        assert_eq!(t.total_staked, 60);
    }

    #[test]
    fn test_withdraw_clamped_to_balance() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.rewards_factor = t.rewards_factor;

        let withdrawn = s.withdraw(9999, 1000, &mut t, &mut v).unwrap();
        assert_eq!(withdrawn, 100);
        assert_eq!(s.balance, 0);
    }

    #[test]
    fn test_withdraw_zero_no_timestamp_update() {
        let mut t = treasury(0);
        let mut v = vesting_done();
        let mut s = new_stake(0);
        s.rewards_factor = t.rewards_factor;
        s.last_withdraw_at = 42;

        let withdrawn = s.withdraw(100, 1000, &mut t, &mut v).unwrap();
        assert_eq!(withdrawn, 0);
        assert_eq!(s.last_withdraw_at, 42);
    }

    #[test]
    fn test_withdraw_updates_rewards_first() {
        let mut t = treasury(100);
        let mut v = Vesting {
            initial_amount: 3600,
            vested_amount: 0,
            start_time: 0,
        };
        let mut s = new_stake(100);

        let withdrawn = s.withdraw(100, ONE_HOUR / 2, &mut t, &mut v).unwrap();
        assert_eq!(withdrawn, 100);
        assert_eq!(s.rewards, 1800);
        assert_eq!(s.balance, 0);
    }

    // -------------------------------------------------------
    // claim + withdraw integration
    // -------------------------------------------------------

    #[test]
    fn test_full_lifecycle() {
        let mut t = treasury(0);
        let mut v = vesting_done();
        let mut s = new_stake(0);

        s.balance = 1000;
        t.total_staked = 1000;

        t.rewards_factor = Numeric::from_fraction(500, 1000);

        let claimed = s.claim(u64::MAX, 100, &mut t, &mut v).unwrap();
        assert_eq!(claimed, 500);
        assert_eq!(s.rewards, 0);

        let withdrawn = s.withdraw(u64::MAX, 200, &mut t, &mut v).unwrap();
        assert_eq!(withdrawn, 1000);
        assert_eq!(s.balance, 0);
        assert_eq!(t.total_staked, 0);

        assert!(s.can_close());
    }

    #[test]
    fn test_late_joiner_no_retroactive_rewards() {
        let mut t = treasury(100);
        let mut v = vesting_done();

        t.rewards_factor = Numeric::from_fraction(1000, 100);

        let mut s = new_stake(100);
        s.rewards_factor = t.rewards_factor;
        t.total_staked = 200;

        t.rewards_factor += Numeric::from_fraction(1000, 200);

        s.update_rewards(100, &mut t, &mut v).unwrap();

        assert_eq!(s.rewards, 500);
    }

    // -------------------------------------------------------
    // new / set_compound_fee / can_close / reserves_ok
    // -------------------------------------------------------

    #[test]
    fn test_stake_new_syncs_rewards_factor() {
        let mut t = treasury(50);
        t.rewards_factor = Numeric::from_fraction(10, 1);
        let s = Stake::new(Pubkey::new_from_array([7; 32]), 1234, &t);

        assert_eq!(s.authority, Pubkey::new_from_array([7; 32]));
        assert_eq!(s.balance, 0);
        assert_eq!(s.compound_fee, 0);
        assert_eq!(s.compound_fee_reserve, 0);
        assert_eq!(s.last_claim_at, 1234);
        assert_eq!(s.last_deposit_at, 1234);
        assert_eq!(s.last_withdraw_at, 1234);
        assert_eq!(s.rewards_factor, t.rewards_factor);
        assert_eq!(s.rewards, 0);
        assert_eq!(s.lifetime_rewards, 0);
    }

    #[test]
    fn test_set_compound_fee_checked_add() {
        let mut s = new_stake(0);
        assert_eq!(s.set_compound_fee(100, 50).unwrap(), 50);
        assert_eq!(s.compound_fee, 100);
        assert_eq!(s.compound_fee_reserve, 50);

        assert_eq!(s.set_compound_fee(200, 25).unwrap(), 25);
        assert_eq!(s.compound_fee, 200);
        assert_eq!(s.compound_fee_reserve, 75);
    }

    #[test]
    fn test_set_compound_fee_overflow() {
        let mut s = new_stake(0);
        s.compound_fee_reserve = u64::MAX;
        let err = s.set_compound_fee(1, 1).unwrap_err();
        assert_eq!(err, OreStakeError::Overflow.into());
    }

    #[test]
    fn test_can_close_and_reserves_ok() {
        let mut s = new_stake(0);
        assert!(s.can_close());
        s.rewards = 1;
        assert!(!s.can_close());
        s.rewards = 0;
        s.balance = 1;
        assert!(!s.can_close());

        assert!(Stake::reserves_ok(10, 10));
        assert!(Stake::reserves_ok(11, 10));
        assert!(!Stake::reserves_ok(9, 10));
    }

    #[test]
    fn test_fee_affordable() {
        let mut s = new_stake(0);
        s.compound_fee = 100;
        assert!(s.fee_affordable(1_000, 900));
        assert!(!s.fee_affordable(999, 900));
        assert!(!s.fee_affordable(u64::MAX, u64::MAX));
    }

    // -------------------------------------------------------
    // deposit
    // -------------------------------------------------------

    #[test]
    fn test_deposit_clamped_to_sender_balance() {
        let mut t = treasury(0);
        let mut v = vesting_done();
        let mut s = new_stake(0);

        let deposited = s.deposit(500, 1000, &mut t, 200, &mut v).unwrap();
        assert_eq!(deposited, 200);
        assert_eq!(s.balance, 200);
        assert_eq!(t.total_staked, 200);
        assert_eq!(s.last_deposit_at, 1000);
    }

    #[test]
    fn test_deposit_overflow() {
        let mut t = treasury(0);
        let mut v = vesting_done();
        let mut s = new_stake(u64::MAX);

        let err = s.deposit(1, 1000, &mut t, 1, &mut v).unwrap_err();
        assert_eq!(err, OreStakeError::Overflow.into());
    }

    // -------------------------------------------------------
    // compound
    // -------------------------------------------------------

    #[test]
    fn test_compound_happy_path() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.compound_fee = 10;
        s.compound_fee_reserve = 25;
        s.last_claim_at = 0;
        s.rewards = 50;
        s.rewards_factor = t.rewards_factor;

        let now = ONE_DAY + 1;
        let outcome = s.compound(now, &mut t, &mut v, 1_000).unwrap();
        assert_eq!(outcome.restaked, 50);
        assert_eq!(outcome.fee_lamports, 10);
        assert_eq!(s.balance, 150);
        assert_eq!(s.rewards, 0);
        assert_eq!(s.compound_fee_reserve, 15);
        assert_eq!(s.last_claim_at, now);
        assert_eq!(s.last_deposit_at, now);
        assert_eq!(t.total_staked, 150);
    }

    #[test]
    fn test_compound_zero_rewards_skips_fee() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.compound_fee = 10;
        s.compound_fee_reserve = 25;
        s.last_claim_at = 0;
        s.rewards = 0;
        s.rewards_factor = t.rewards_factor;

        let outcome = s.compound(ONE_DAY + 1, &mut t, &mut v, 1_000).unwrap();
        assert_eq!(outcome.restaked, 0);
        assert_eq!(outcome.fee_lamports, 0);
        assert_eq!(s.compound_fee_reserve, 25);
    }

    #[test]
    fn test_compound_rejects_zero_fee() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.compound_fee = 0;
        s.compound_fee_reserve = 10;
        s.last_claim_at = 0;

        let err = s.compound(ONE_DAY + 1, &mut t, &mut v, 1_000).unwrap_err();
        assert_eq!(err, ProgramError::InvalidAccountData);
    }

    #[test]
    fn test_compound_rejects_insufficient_reserve() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.compound_fee = 10;
        s.compound_fee_reserve = 9;
        s.last_claim_at = 0;

        let err = s.compound(ONE_DAY + 1, &mut t, &mut v, 1_000).unwrap_err();
        assert_eq!(err, ProgramError::InvalidAccountData);
    }

    #[test]
    fn test_compound_rejects_cooldown() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.compound_fee = 10;
        s.compound_fee_reserve = 10;
        s.last_claim_at = 100;
        s.rewards = 50;
        s.rewards_factor = t.rewards_factor;

        let err = s
            .compound(100 + ONE_DAY, &mut t, &mut v, 1_000)
            .unwrap_err();
        assert_eq!(err, ProgramError::InvalidAccountData);
    }

    #[test]
    fn test_compound_cooldown_overflow() {
        let mut t = treasury(100);
        let mut v = vesting_done();
        let mut s = new_stake(100);
        s.compound_fee = 10;
        s.compound_fee_reserve = 10;
        s.last_claim_at = i64::MAX;

        let err = s.compound(i64::MAX, &mut t, &mut v, 1_000).unwrap_err();
        assert_eq!(err, OreStakeError::Overflow.into());
    }
}
