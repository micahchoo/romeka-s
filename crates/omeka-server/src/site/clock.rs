//! The wall clock a public page prints its dates on.
//!
//! The rows hold UTC, and upstream's `View\Helper\I18n::dateFormat` moves a date
//! to the `time_zone` setting before it prints it. So does this module, for the
//! two dates of the `pageDateTime` block, the only place the public site prints
//! a stored date. A date inside a value is text and never comes here.

use chrono::{NaiveDateTime, TimeDelta};
use jiff::tz::TimeZone;
use omeka_core::resource::Timestamp;
use omeka_core::site::{BlockData, SitePage};
use omeka_db::DbPool;

use super::SiteError;

/// When a page was made and when it was last changed.
pub(super) type PageDates = (Option<Timestamp>, Option<Timestamp>);

/// `dates` in the installation's time zone. The setting is read only when the
/// page has a block that prints them.
pub(super) async fn page_dates(
    pool: &DbPool,
    page: &SitePage,
    dates: PageDates,
) -> Result<PageDates, SiteError> {
    let prints = page
        .blocks
        .iter()
        .any(|block| matches!(block.data, BlockData::PageDateTime(_)));
    if !prints {
        return Ok(dates);
    }
    let zone = omeka_api::settings::time_zone(pool).await?;
    let local = |date: Timestamp| Timestamp::from_naive(in_zone(date.as_naive(), &zone));
    Ok((dates.0.map(local), dates.1.map(local)))
}

/// `utc` on the clock of `zone`, or unchanged when the zone data lacks the name.
fn in_zone(utc: NaiveDateTime, zone: &str) -> NaiveDateTime {
    let Ok(zone) = TimeZone::get(zone) else {
        return utc;
    };
    let Ok(instant) = jiff::Timestamp::from_second(utc.and_utc().timestamp()) else {
        return utc;
    };
    let offset = TimeDelta::seconds(zone.to_offset(instant).seconds().into());
    utc.checked_add_signed(offset).unwrap_or(utc)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use omeka_api::time_zones::TIME_ZONES;

    use super::*;

    fn shown(utc: &str, zone: &str) -> String {
        let utc = NaiveDateTime::parse_from_str(utc, "%Y-%m-%d %H:%M").unwrap();
        in_zone(utc, zone).format("%Y-%m-%d %H:%M").to_string()
    }

    #[test]
    fn a_time_moves_to_the_zone_and_can_change_its_day() {
        assert_eq!(
            shown("2026-10-16 20:15", "Asia/Kolkata"),
            "2026-10-17 01:45"
        );
        assert_eq!(shown("2026-10-16 20:15", "UTC"), "2026-10-16 20:15");
    }

    #[test]
    fn the_offset_is_the_one_of_that_day() {
        assert_eq!(
            shown("2026-01-15 12:00", "America/New_York"),
            "2026-01-15 07:00"
        );
        assert_eq!(
            shown("2026-07-15 12:00", "America/New_York"),
            "2026-07-15 08:00"
        );
    }

    #[test]
    fn a_name_the_zone_data_lacks_prints_utc() {
        assert_eq!(
            shown("2026-10-16 20:15", "Mars/Olympus"),
            "2026-10-16 20:15"
        );
    }

    /// The setting's list and the bundled zone data are two tables.
    #[test]
    fn every_zone_the_settings_offer_is_known() {
        let unknown: Vec<&&str> = TIME_ZONES
            .iter()
            .filter(|name| TimeZone::get(name).is_err())
            .collect();
        assert!(unknown.is_empty(), "{unknown:?}");
    }
}
