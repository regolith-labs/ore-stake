use serde::{Deserialize, Serialize};
use steel::*;

use super::{OreAccount, Treasury, MIN_DISTRIBUTE_AMOUNT, ONE_HOUR};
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
    pub fn vest(&mut self, clock: &Clock, treasury: &mut Treasury) -> Result<u64, ProgramError> {
        if clock.unix_timestamp < self.start_time {
            return Ok(0);
        }
        let time_elapsed = clock.unix_timestamp - self.start_time;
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
        clock: &Clock,
        treasury: &mut Treasury,
    ) -> Result<(), ProgramError> {
        if treasury.total_staked == 0 {
            return Err(OreStakeError::NoDeposits.into());
        }

        // Vest any unvested ORE into the treasury.
        self.vest(clock, treasury)?;

        let end = self.start_time.saturating_add(ONE_HOUR);
        let active = clock.unix_timestamp < end && self.vested_amount < self.initial_amount;
        if amount < MIN_DISTRIBUTE_AMOUNT && active {
            // Dust joins the current window so the clock cannot be pushed out.
            self.initial_amount += amount;
        } else {
            // Restart rather than rewind, so a new amount never speeds up ORE already vesting.
            self.initial_amount = self.initial_amount - self.vested_amount + amount;
            self.vested_amount = 0;
            self.start_time = clock.unix_timestamp;
        }
        Ok(())
    }
}

account!(OreAccount, Vesting);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::error::OreStakeError;

    fn clock(ts: i64) -> Clock {
        Clock {
            slot: 0,
            epoch_start_timestamp: 0,
            epoch: 0,
            leader_schedule_epoch: 0,
            unix_timestamp: ts,
        }
    }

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

        // 25% elapsed
        let amount = v.vest(&clock(ONE_HOUR / 4), &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 900);

        // 50% elapsed (incremental)
        let amount = v.vest(&clock(ONE_HOUR / 2), &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 1800);

        // 75% elapsed
        let amount = v.vest(&clock(3 * ONE_HOUR / 4), &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 2700);

        // 100% elapsed
        let amount = v.vest(&clock(ONE_HOUR), &mut t).unwrap();
        assert_eq!(amount, 900);
        assert_eq!(v.vested_amount, 3600);
        assert_eq!(v.vested_amount, v.initial_amount);
    }

    #[test]
    fn test_vest_caps_at_initial_amount() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        // 2x ONE_HOUR -- should still cap at initial_amount
        let amount = v.vest(&clock(2 * ONE_HOUR), &mut t).unwrap();
        assert_eq!(amount, 3600);
        assert_eq!(v.vested_amount, 3600);

        // Further calls return 0
        let amount = v.vest(&clock(3 * ONE_HOUR), &mut t).unwrap();
        assert_eq!(amount, 0);
    }

    #[test]
    fn test_vest_clock_before_start_returns_zero() {
        let mut v = vesting(3600, 1000);
        let mut t = treasury(100);

        let amount = v.vest(&clock(500), &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }

    #[test]
    fn test_vest_clock_exactly_at_start() {
        let mut v = vesting(3600, 1000);
        let mut t = treasury(100);

        let amount = v.vest(&clock(1000), &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, 0);
    }

    #[test]
    fn test_vest_zero_total_staked_orphans_rewards() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(0); // no stakers

        let amount = v.vest(&clock(ONE_HOUR), &mut t).unwrap();
        assert_eq!(amount, 3600);
        assert_eq!(v.vested_amount, 3600);
        // rewards_factor unchanged -- tokens orphaned by design
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }

    #[test]
    fn test_vest_updates_rewards_factor() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        v.vest(&clock(ONE_HOUR), &mut t).unwrap();

        // rewards_factor should be 3600/100 = 36
        let expected = Numeric::from_fraction(3600, 100);
        assert_eq!(t.rewards_factor, expected);
    }

    #[test]
    fn test_vest_incremental_rewards_factor() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        v.vest(&clock(ONE_HOUR / 2), &mut t).unwrap();
        let rf_half = t.rewards_factor;

        v.vest(&clock(ONE_HOUR), &mut t).unwrap();
        let rf_full = t.rewards_factor;

        // Full vesting rewards_factor should be 2x half
        let expected_half = Numeric::from_fraction(1800, 100);
        let expected_full = Numeric::from_fraction(3600, 100);
        assert_eq!(rf_half, expected_half);
        assert_eq!(rf_full, expected_full);
    }

    #[test]
    fn test_vest_zero_initial_amount() {
        let mut v = vesting(0, 0);
        let mut t = treasury(100);

        let amount = v.vest(&clock(ONE_HOUR), &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, 0);
    }

    #[test]
    fn test_vest_idempotent_same_timestamp() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        let a1 = v.vest(&clock(ONE_HOUR / 2), &mut t).unwrap();
        let rf1 = t.rewards_factor;

        let a2 = v.vest(&clock(ONE_HOUR / 2), &mut t).unwrap();
        let rf2 = t.rewards_factor;

        assert_eq!(a1, 1800);
        assert_eq!(a2, 0);
        assert_eq!(rf1, rf2);
    }

    #[test]
    fn test_vest_stakers_leave_mid_vest() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        // First half vests normally
        v.vest(&clock(ONE_HOUR / 2), &mut t).unwrap();
        let rf_after_first = t.rewards_factor;
        assert_eq!(v.vested_amount, 1800);

        // All stakers leave
        t.total_staked = 0;

        // Second half vests but rewards_factor doesn't change
        v.vest(&clock(ONE_HOUR), &mut t).unwrap();
        assert_eq!(v.vested_amount, 3600);
        assert_eq!(t.rewards_factor, rf_after_first);
    }

    #[test]
    fn test_vest_far_future_does_not_overflow() {
        // 10_000 ORE. The linear product wraps u64 about 2.1 years after start.
        let initial: u64 = 1_000_000_000_000_000;
        let mut v = vesting(initial, 0);
        let mut t = treasury(1_000);

        let amount = v.vest(&clock(ONE_HOUR), &mut t).unwrap();
        assert_eq!(amount, initial);
        assert_eq!(v.vested_amount, initial);
        let factor_after_hour = t.rewards_factor;

        let fuse = (u128::from(u64::MAX) * ONE_HOUR as u128) / u128::from(initial) + 1;
        let amount = v.vest(&clock(fuse as i64), &mut t).unwrap();
        assert_eq!(amount, 0);
        assert_eq!(v.vested_amount, initial);
        assert_eq!(t.rewards_factor, factor_after_hour);
    }

    #[test]
    fn test_vest_partial_then_far_future_pays_remainder_only() {
        let mut v = vesting(3600, 0);
        let mut t = treasury(100);

        assert_eq!(v.vest(&clock(ONE_HOUR / 2), &mut t).unwrap(), 1800);
        let factor = t.rewards_factor;

        assert_eq!(v.vest(&clock(ONE_HOUR * 10_000), &mut t).unwrap(), 1800);
        assert_eq!(v.vested_amount, 3600);
        assert_eq!(t.rewards_factor, factor + Numeric::from_fraction(1800, 100));
    }

    #[test]
    fn test_vest_checked_sub_rejects_broken_schedule() {
        let mut v = vesting(100, 0);
        v.vested_amount = 150;
        let mut t = treasury(10);

        let err = v.vest(&clock(ONE_HOUR), &mut t).unwrap_err();
        assert_eq!(err, OreStakeError::Overflow.into());
        assert_eq!(v.vested_amount, 150);
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }

    // -------------------------------------------------------
    // distribute
    // -------------------------------------------------------

    #[test]
    fn test_distribute_starts_fresh_when_complete() {
        let mut v = Vesting {
            initial_amount: 1000,
            vested_amount: 1000,
            start_time: 0,
        };
        let mut t = treasury(100);

        v.distribute(500, &clock(10_000), &mut t).unwrap();
        assert_eq!(v.initial_amount, 500);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(v.start_time, 10_000);

        // Expired schedule that still had unvested tokens: vest pays the remainder,
        // then the new amount starts a fresh hour.
        let mut v = Vesting {
            initial_amount: 3600,
            vested_amount: 900,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = ONE_HOUR;

        v.distribute(500, &clock(now), &mut t).unwrap();
        assert_eq!(v.initial_amount, 500);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(v.start_time, now);
        assert_eq!(t.rewards_factor, Numeric::from_fraction(2700, 100));
    }

    #[test]
    fn test_distribute_restarts_active_schedule() {
        let mut v = Vesting {
            initial_amount: 3600,
            vested_amount: 1800,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = ONE_HOUR / 2;

        v.distribute(MIN_DISTRIBUTE_AMOUNT, &clock(now), &mut t)
            .unwrap();
        assert_eq!(v.initial_amount, 1800 + MIN_DISTRIBUTE_AMOUNT);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(v.start_time, now);

        // Mid-schedule: vest pays out first, then the remainder restarts with the new amount.
        let mut v = Vesting {
            initial_amount: 3600,
            vested_amount: 0,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = ONE_HOUR / 2;

        v.distribute(MIN_DISTRIBUTE_AMOUNT, &clock(now), &mut t)
            .unwrap();
        assert_eq!(v.initial_amount, 1800 + MIN_DISTRIBUTE_AMOUNT);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(t.rewards_factor, Numeric::from_fraction(1800, 100));
        assert_eq!(v.start_time, now);
    }

    #[test]
    fn test_distribute_steady_inflow_vests_at_inflow_rate() {
        let mut v = vesting(0, 0);
        let mut t = treasury(100);
        let amount = MIN_DISTRIBUTE_AMOUNT;
        let period = ONE_HOUR / 12;
        for i in 0..96 {
            let now = i * period;
            let paid = v.vest(&clock(now), &mut t).unwrap();
            if now >= 4 * ONE_HOUR {
                assert!(
                    paid > amount * 9 / 10 && paid < amount * 11 / 10,
                    "paid {paid}"
                );
            }
            v.distribute(amount, &clock(now), &mut t).unwrap();
        }
    }

    #[test]
    fn test_distribute_dust_keeps_active_window() {
        let mut v = Vesting {
            initial_amount: MIN_DISTRIBUTE_AMOUNT,
            vested_amount: 0,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = ONE_HOUR / 2;
        let dust = 26;

        v.distribute(dust, &clock(now), &mut t).unwrap();
        assert_eq!(v.start_time, 0);
        assert_eq!(v.initial_amount, MIN_DISTRIBUTE_AMOUNT + dust);
        assert_eq!(v.vested_amount, MIN_DISTRIBUTE_AMOUNT / 2);
        assert_eq!(
            t.rewards_factor,
            Numeric::from_fraction(MIN_DISTRIBUTE_AMOUNT / 2, 100)
        );

        let paid_at_end = v.vest(&clock(ONE_HOUR), &mut t).unwrap();
        assert_eq!(paid_at_end, MIN_DISTRIBUTE_AMOUNT / 2 + dust);
        assert_eq!(v.vested_amount, v.initial_amount);
    }

    #[test]
    fn test_distribute_minimum_restarts_active_window() {
        let mut v = Vesting {
            initial_amount: MIN_DISTRIBUTE_AMOUNT,
            vested_amount: 0,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = ONE_HOUR / 2;

        v.distribute(MIN_DISTRIBUTE_AMOUNT, &clock(now), &mut t)
            .unwrap();
        assert_eq!(v.start_time, now);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(
            v.initial_amount,
            MIN_DISTRIBUTE_AMOUNT / 2 + MIN_DISTRIBUTE_AMOUNT
        );
    }

    #[test]
    fn test_distribute_dust_after_window_restarts() {
        let mut v = Vesting {
            initial_amount: MIN_DISTRIBUTE_AMOUNT,
            vested_amount: MIN_DISTRIBUTE_AMOUNT,
            start_time: 0,
        };
        let mut t = treasury(100);
        let now = ONE_HOUR;
        let dust = 26;

        v.distribute(dust, &clock(now), &mut t).unwrap();
        assert_eq!(v.initial_amount, dust);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(v.start_time, now);
    }

    #[test]
    fn test_distribute_dust_pings_do_not_defer_vesting() {
        let lump = MIN_DISTRIBUTE_AMOUNT;
        let mut v = vesting(0, 0);
        let mut t = treasury(100);
        v.distribute(lump, &clock(0), &mut t).unwrap();
        let mut vested = 0u64;
        for now in 1..=ONE_HOUR {
            vested += v.vest(&clock(now), &mut t).unwrap();
            if now < ONE_HOUR {
                v.distribute(1, &clock(now), &mut t).unwrap();
            }
        }
        // Restart-on-dust paid about 63% of the lump in the first hour.
        // Keeping the window pays the lump plus every dust unit by the original end.
        let dust_units = (ONE_HOUR - 1) as u64;
        assert_eq!(vested, lump + dust_units);
        assert!(vested > lump * 9 / 10);
    }

    #[test]
    fn test_distribute_no_deposits_errors() {
        let mut v = vesting(0, 0);
        let mut t = treasury(0);

        let err = v.distribute(100, &clock(1_000), &mut t).unwrap_err();
        assert_eq!(err, OreStakeError::NoDeposits.into());
        assert_eq!(v.initial_amount, 0);
        assert_eq!(v.vested_amount, 0);
        assert_eq!(v.start_time, 0);
        assert_eq!(t.rewards_factor, Numeric::ZERO);
    }
}
