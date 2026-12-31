//! The calendar day a lock line last changed.

use std::fmt;
use std::num::TryFromIntError;
use std::ops::Range;
use std::str::FromStr;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::error::{Error, Result, error};

/// A calendar day, in UTC, written `YYYY-MM-DD`.
///
/// # Examples
///
/// ```
/// use chonkstore::Day;
///
/// let day: Day = "2024-02-29".parse()?;
/// assert_eq!(day.to_string(), "2024-02-29");
/// assert!("2023-02-29".parse::<Day>().is_err());
/// # Ok::<(), chonkstore::Error>(())
/// ```
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Day {
    year: u16,
    month: u8,
    #[expect(
        clippy::struct_field_names,
        reason = "the day of the month is called the day, as `year` and `month` are called what \
                  they are, and any other name for it would be harder to read"
    )]
    day: u8,
}

impl Day {
    /// Today in UTC, so that two machines publishing at the same moment agree on the day.
    ///
    /// # Errors
    ///
    /// Fails with [`ErrorKind::Unavailable`](crate::ErrorKind::Unavailable) if the system clock is
    /// set before 1970 or after the year 65535.
    pub fn today() -> Result<Self> {
        let seconds = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|e| {
                error!(
                    Unavailable,
                    source = e,
                    "the system clock is set before 1970"
                )
            })?
            .as_secs();
        Self::from_days_since_epoch(seconds / 86_400)
    }

    /// The day `days` after 1970-01-01, by Howard Hinnant's `civil_from_days`.
    fn from_days_since_epoch(days: u64) -> Result<Self> {
        let z = days + 719_468;
        let era = z / 146_097;
        let day_of_era = z % 146_097;
        let year_of_era =
            (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let shifted_month = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
        let month = if shifted_month < 10 {
            shifted_month + 3
        } else {
            shifted_month - 9
        };
        let year = year_of_era + era * 400 + u64::from(month <= 2);
        let small = |e: TryFromIntError| {
            error!(
                Bug,
                source = e,
                "a month or a day of the month is above 255"
            )
        };
        Ok(Self {
            year: u16::try_from(year).map_err(|e| {
                error!(
                    Unavailable,
                    source = e,
                    "the system clock is past the year 65535"
                )
            })?,
            month: u8::try_from(month).map_err(small)?,
            day: u8::try_from(day).map_err(small)?,
        })
    }
}

impl fmt::Display for Day {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }
}

/// Parses `YYYY-MM-DD`, and refuses a day the calendar does not have.
impl FromStr for Day {
    type Err = Error;

    fn from_str(text: &str) -> Result<Self> {
        let invalid = || error!(InvalidInput, "{text:?} is not a day written YYYY-MM-DD");
        let bytes = text.as_bytes();
        let shape = bytes.len() == 10
            && bytes.iter().enumerate().all(|(index, byte)| match index {
                4 | 7 => *byte == b'-',
                _ => byte.is_ascii_digit(),
            });
        if !shape {
            return Err(invalid());
        }
        let digits = |range: Range<usize>| text.get(range).ok_or_else(invalid);
        let year: u16 = digits(0..4)?.parse().map_err(|_| invalid())?;
        let month: u8 = digits(5..7)?.parse().map_err(|_| invalid())?;
        let day: u8 = digits(8..10)?.parse().map_err(|_| invalid())?;
        let leap =
            year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
        let days_in_month = match month {
            1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
            4 | 6 | 9 | 11 => 30,
            2 if leap => 29,
            2 => 28,
            _ => return Err(invalid()),
        };
        if day == 0 || day > days_in_month {
            return Err(invalid());
        }
        Ok(Self { year, month, day })
    }
}

#[cfg(test)]
mod test {
    use anyhow::Result;

    use super::Day;

    #[test]
    fn days_since_1970_give_the_calendar_day() -> Result<()> {
        for (days, written) in [
            (0, "1970-01-01"),
            (19_723, "2024-01-01"),
            (19_782, "2024-02-29"),
            (20_434, "2025-12-12"),
            (20_799, "2026-12-12"),
        ] {
            assert_eq!(Day::from_days_since_epoch(days)?.to_string(), written);
        }
        assert!(Day::today().is_ok());
        Ok(())
    }

    #[test]
    fn only_days_the_calendar_has_are_read() -> Result<()> {
        for good in ["2024-02-29", "2000-02-29", "2026-12-31"] {
            assert_eq!(good.parse::<Day>()?.to_string(), good);
        }
        for bad in [
            "2026-02-29",
            "1900-02-29",
            "2026-13-01",
            "2026-00-10",
            "2026-01-00",
            "2026-1-01",
            "20261201",
            "+026-01-01",
        ] {
            assert!(bad.parse::<Day>().is_err(), "{bad:?} was accepted");
        }
        Ok(())
    }
}
