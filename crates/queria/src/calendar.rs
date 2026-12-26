//! Days and calendar dates, for adapters that need the parts of a date.

/// The year, month and day of a number of days since 1970-01-01, by Howard Hinnant's
/// `civil_from_days`.
pub fn date(days: i64) -> (i64, u8, u8) {
    let shifted = days + 719_468;
    let era = shifted.div_euclid(146_097);
    let of_era = shifted.rem_euclid(146_097);
    let year = (of_era - of_era / 1460 + of_era / 36_524 - of_era / 146_096) / 365;
    let of_year = of_era - (365 * year + year / 4 - year / 100);
    let shifted_month = (5 * of_year + 2) / 153;
    let day = of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 { shifted_month + 3 } else { shifted_month - 9 };
    (year + era * 400 + i64::from(month <= 2), month as u8, day as u8)
}

/// The days from 1970-01-01 to a date, by Howard Hinnant's `days_from_civil`.
pub fn days(year: i64, month: u8, day: u8) -> i64 {
    let (month, day) = (i64::from(month), i64::from(day));
    let year = year - i64::from(month <= 2);
    let era = year.div_euclid(400);
    let of_era = year.rem_euclid(400);
    let of_year = (153 * (if month > 2 { month - 3 } else { month + 9 }) + 2) / 5 + day - 1;
    era * 146_097 + of_era * 365 + of_era / 4 - of_era / 100 + of_year - 719_468
}

#[cfg(test)]
mod tests {
    use super::{date, days};

    #[test]
    fn both_ways() {
        assert_eq!(date(0), (1970, 1, 1));
        assert_eq!(date(-1), (1969, 12, 31));
        assert_eq!(date(2_932_896), (9999, 12, 31));
        assert_eq!(days(2024, 2, 29) + 1, days(2024, 3, 1));
        for number in (-719_528..2_932_896).step_by(17) {
            let (year, month, day) = date(number);
            assert_eq!(days(year, month, day), number, "{year}-{month}-{day}");
        }
    }
}
