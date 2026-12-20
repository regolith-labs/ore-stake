use serde::{Deserialize, Serialize};
use steel::*;

use super::{OreAccount, Treasury, ONE_HOUR};
use crate::error::OreStakeError;

/// Vesting account tracks reward vesting into the treasury.
#[repr(C)]
#[derive(Clone, Copy, Debug, PartialEq, Pod, Zeroable, Serialize, Deserialize)]
pub struct Vesting {
    /// The initial amount of ORE to be vested into the treasury.
    pub initial_amount: u64,

    /// The total amount of ORE that has been vested into the treasury.
    pub vested_amount: u64,

    /// The start timestamp of the current vesting schedule.
    pub start_time: i64,
}

impl Vesting {
    pub fn vest(&mut self, now: i64, treasury: &mut Treasury) -> Result<u64, ProgramError> {
        if now < self.start_time {
            return Ok(0);
        }
        let time_elapsed = now - self.start_time;
        // A completed hour is fully vested. The linear product is only evaluated
        // before then, where the result is strictly less than initial_amount.
        let vested_amount = if time_elapsed >= ONE_HOUR {
            self.initial_amount
        } else {
            ((self.initial_amount as u128 * time_elapsed as u128) / ONE_HOUR as u128) as u64
        };
        let amount = vested_amount
            .checked_sub(self.vested_amount)
            .ok_or(OreStakeError::Overflow)?;
        if treasury.total_staked > 0 {
            treasury.rewards_factor += Numeric::from_fraction(amount, treasury.total_staked);
        }
        self.vested_amount = vested_amount;
        Ok(amount)
    }

    pub fn distribute(
        &mut self,
        amount: u64,
        now: i64,
        treasury: &mut Treasury,
    ) -> Result<bool, ProgramError> {
        if amount == 0 {
            return Ok(false);
        }
        if treasury.total_staked == 0 {
            return Err(OreStakeError::NoDeposits.into());
        }

        self.vest(now, treasury)?;

        if self.vested_amount >= self.initial_amount {
            self.initial_amount = amount;
            self.vested_amount = 0;
            self.start_time = now;
        } else {
            let new_initial = self
                .initial_amount
                .checked_add(amount)
                .ok_or(OreStakeError::Overflow)?;
            let new_elapsed = (self.vested_amount as u128)
                .saturating_mul(ONE_HOUR as u128)
                .div_ceil(new_initial as u128) as i64;
            self.start_time = now
                .checked_sub(new_elapsed)
                .ok_or(OreStakeError::Overflow)?;
            self.initial_amount = new_initial;
        }

        Ok(true)
    }
}

account!(OreAccount, Vesting);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::OreStakeError;

    fn treasury(total_staked: u64) -> Treasury {
        Treasury {
            rewards_factor: Numeric::ZERO,
            total_staked,
        }
    }

    fn vesting(initial_amount: u64, start_time: i64) -> Vesting {
        Vesting {
            initial_amount,
            vested_amount: 0,
            start_time,
        }
    }

    #[test]
    fn test_vest_linear_proportional() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        let amount = v.vest(ONE_HOUR / 4, &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 900);

        let amount = v.vest(ONE_HOUR / 2, &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 1800);

        let amount = v.vest(3 * ONE_HOUR / 4, &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 2700);

        let amount = v.vest(ONE_HOUR, &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 3600);
        assert_eq!(v.vested_amount, v.initial_amount);
    }

    #[test]
    fn test_vest_caps_at_initial_amount() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        let amount = v.vest(2 * ONE_HOUR, &mut t).unwrap();
        assert_eq!(amount, 3600);
        assert_eq!(v.vested_amount, 3600);

        let amount = v.vest(3 * ONE_HOUR, &mut t).unwrap();
        assert_eq!(amount, 0);
    }

    #[test]
    fn test_vest_clock_before_start_returns_zero() {
        let mut v = vesting(3600, 1000);
        let mut t = treasury(100);

        let amount = v.vest(500, &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }

    #[test]
    fn test_vest_clock_exactly_at_start() {
        let mut v = vesting(3600, 1000);
        let mut t = treasury(100);

        let amount = v.vest(1000, &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, 0);
    }

    #[test]
    fn test_vest_zero_total_staked_orphans_rewards() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(0);

        let amount = v.vest(ONE_HOUR, &mut t).unwrap();
        assert_eq!(amount, 3600);
        assert_eq!(v.vested_amount, 3600);
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }

    #[test]
    fn test_vest_updates_rewards_factor() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        v.vest(ONE_HOUR, &mut t).unwrap();

        let expected = Numeric::from_fraction(3600, 100);
        assert_eq!(t.rewards_factor, expected);
    }

    #[test]
    fn test_vest_incremental_rewards_factor() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        v.vest(ONE_HOUR / 2, &mut t).unwrap();
        let rf_half = t.rewards_factor;

        v.vest(ONE_HOUR, &mut t).unwrap();
        let rf_full = t.rewards_factor;

        let expected_half = Numeric::from_fraction(1800, 100);
        let expected_full = Numeric::from_fraction(3600, 100);
        assert_eq!(rf_half, expected_half);
        assert_eq!(rf_full, expected_full);
    }

    #[test]
    fn test_vest_zero_initial_amount() {
        let mut v = vesting(0, 0);
        let mut t = treasury(100);

        let amount = v.vest(ONE_HOUR, &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, 0);
    }

    #[test]
    fn test_vest_idempotent_same_timestamp() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        let a1 = v.vest(ONE_HOUR / 2, &mut t).unwrap();
        let rf1 = t.rewards_factor;

        let a2 = v.vest(ONE_HOUR / 2, &mut t).unwrap();
        let rf2 = t.rewards_factor;

        assert_eq!(a1, 1800);
        assert_eq!(a2, 0);
        assert_eq!(rf1, rf2);
    }

    #[test]
    fn test_vest_stakers_leave_mid_vest() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        v.vest(ONE_HOUR / 2, &mut t).unwrap();
        let rf_after_first = t.rewards_factor;
        assert_eq!(v.vested_amount, 1800);

        t.total_staked = 0;

        v.vest(ONE_HOUR, &mut t).unwrap();
        assert_eq!(v.vested_amount, 3600);
        assert_eq!(t.rewards_factor, rf_after_first);
    }

    #[test]
    fn test_vest_far_future_does_not_overflow() {
        let initial: u64 = 1_000_000_000_000_000;
        let mut v = vesting(initial, 0);
        let mut t = treasury(1_000);

        let amount = v.vest(ONE_HOUR, &mut t).unwrap();
        assert_eq!(amount, initial);
        assert_eq!(v.vested_amount, initial);
        let factor_after_hour = t.rewards_factor;

        let fuse = (u128::from(u64::MAX) * ONE_HOUR as u128) / u128::from(initial) + 1;
        let amount = v.vest(fuse as i64, &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, initial);
        assert_eq!(t.rewards_factor, factor_after_hour);
    }

    #[test]
    fn test_vest_partial_then_far_future_pays_remainder_only() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        assert_eq!(v.vest(ONE_HOUR / 2, &mut t).unwrap(), 1800);
        let factor = t.rewards_factor;

        assert_eq!(v.vest(ONE_HOUR * 10_000, &mut t).unwrap(), 1800);
        assert_eq!(v.vested_amount, 3600);
        assert_eq!(t.rewards_factor, factor + Numeric::from_fraction(1800, 100));
    }

    #[test]
    fn test_vest_checked_sub_rejects_broken_schedule() {
        let mut v = vesting(100, 0);
        v.vested_amount = 150;
        let mut t = treasury(10);

        let err = v.vest(ONE_HOUR, &mut t).unwrap_err();
        assert_eq!(err, OreStakeError::Overflow.into());
        assert_eq!(v.vested_amount, 150);
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }

    // -------------------------------------------------------
    // distribute
    // -------------------------------------------------------

    #[test]
    fn test_distribute_zero_amount_is_noop() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);
        v.vested_amount = 100;

        assert!(!v.distribute(0, 500, &mut t).unwrap());
        assert_eq!(v.initial_amount, 3600);
        assert_eq!(v.vested_amount, 100);
        assert_eq!(v.start_time, 0);
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }

    #[test]
    fn test_distribute_no_deposits_errors() {
        let mut v = vesting(0, 0);
        let mut t = treasury(0);

        let err = v.distribute(100, 1_000, &mut t).unwrap_err();
        assert_eq!(err, OreStakeError::NoDeposits.into());
    }

    #[test]
    fn test_distribute_starts_fresh_when_complete() {
        let mut v = Vesting {
            initial_amount: 1000,
            vested_amount: 1000,
            start_time: 0,
        };
        let mut t = treasury(100);

        assert!(v.distribute(500, 10_000, &mut t).unwrap());
        assert_eq!(v.initial_amount, 500);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(v.start_time, 10_000);
    }

    #[test]
    fn test_distribute_extends_active_schedule() {
        let mut v = Vesting {
            initial_amount: 3600,
            vested_amount: 1800,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = ONE_HOUR / 2;

        assert!(v.distribute(3600, now, &mut t).unwrap());
        assert_eq!(v.initial_amount, 7200);
        assert_eq!(v.vested_amount, 1800);
        let expected_elapsed = (1800u128).saturating_mul(ONE_HOUR as u128).div_ceil(7200) as i64;
        assert_eq!(v.start_time, now - expected_elapsed);
    }

    #[test]
    fn test_distribute_overflow_on_initial_amount() {
        let mut v = Vesting {
            initial_amount: u64::MAX,
            vested_amount: 0,
            start_time: 0,
        };
        let mut t = treasury(100);

        let err = v.distribute(1, 100, &mut t).unwrap_err();
        assert_eq!(err, OreStakeError::Overflow.into());
    }

    #[test]
    fn test_distribute_overflow_on_start_time_sub() {
        let mut v = Vesting {
            initial_amount: 2,
            vested_amount: 1,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = i64::MIN;

        let err = v.distribute(2, now, &mut t).unwrap_err();
        assert_eq!(err, OreStakeError::Overflow.into());
    }
}
