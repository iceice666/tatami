//! The date and the time for the bar and the calendar.

use std::time::Duration;

use chrono::{DateTime, Datelike, Local, Months, NaiveDate, TimeZone, Timelike};
use iced::futures::{SinkExt, Stream};

/// A month of the calendar.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Month {
    /// For example `December 2026`.
    pub title: String,
    /// The weeks start on Monday. `None` is a day of a different month.
    pub weeks: Vec<[Option<u32>; 7]>,
    pub today: Option<u32>,
}

/// The month, the day, and the Chinese name of the weekday.
pub fn date() -> String {
    date_text(Local::now().date_naive())
}

fn date_text(day: NaiveDate) -> String {
    let weekday = ["一", "二", "三", "四", "五", "六", "日"];
    let weekday = weekday[day.weekday().num_days_from_monday() as usize];
    format!("{} {weekday}", day.format("%m/%d"))
}

pub fn time() -> String {
    Local::now().format("%H:%M").to_string()
}

/// Sends a value at the start of each minute.
pub fn minutes() -> impl Stream<Item = ()> {
    iced::stream::channel(1, async |mut sender| {
        loop {
            let rest = 60 - Local::now().second().min(59);
            tokio::time::sleep(Duration::from_secs(rest.into())).await;
            if sender.send(()).await.is_err() {
                return;
            }
        }
    })
}

/// The month with this distance from the current month.
pub fn month(offset: i32) -> Option<Month> {
    month_at(Local::now().date_naive(), offset)
}

fn month_at(today: NaiveDate, offset: i32) -> Option<Month> {
    let first = today.with_day(1)?;
    let distance = Months::new(offset.unsigned_abs());
    let first = if offset < 0 {
        first.checked_sub_months(distance)?
    } else {
        first.checked_add_months(distance)?
    };
    let empty = first.weekday().num_days_from_monday() as usize;
    let days = first
        .iter_days()
        .take_while(|day| day.month() == first.month());
    let days: Vec<_> = std::iter::repeat_n(None, empty)
        .chain(days.map(|day| Some(day.day())))
        .collect();
    let week = |days: &[Option<u32>]| {
        let mut week = [None; 7];
        week[..days.len()].copy_from_slice(days);
        week
    };
    Some(Month {
        title: first.format("%B %Y").to_string(),
        weeks: days.chunks(7).map(week).collect(),
        today: (offset == 0).then(|| today.day()),
    })
}

/// The time of a notification, in milliseconds since 1970.
pub fn moment(milliseconds: u64) -> String {
    let time = i64::try_from(milliseconds).ok();
    let time = time.and_then(|time| Local.timestamp_millis_opt(time).single());
    time.map_or_else(String::new, |time| moment_at(time, Local::now()))
}

fn moment_at(time: DateTime<Local>, now: DateTime<Local>) -> String {
    let format = if time.date_naive() == now.date_naive() {
        "%H:%M"
    } else {
        "%m/%d %H:%M"
    };
    time.format(format).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_date_has_the_weekday() {
        let day = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        assert_eq!(date_text(day), "12/25 五");
    }

    #[test]
    fn the_weeks_start_on_monday() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 25).unwrap();
        let month = month_at(today, 0).unwrap();
        assert_eq!(month.title, "December 2026");
        // 2026-12-01 is a Tuesday.
        assert_eq!(month.weeks[0][..3], [None, Some(1), Some(2)]);
        assert_eq!(month.weeks.last().unwrap()[3], Some(31));
        assert_eq!(month.weeks.last().unwrap()[4], None);
        assert_eq!(month.today, Some(25));
        assert_eq!(month_at(today, 2).unwrap().title, "February 2027");
        let old = month_at(today, -12).unwrap();
        assert_eq!((&*old.title, old.today), ("December 2025", None));
    }

    #[test]
    fn an_old_moment_has_a_date() {
        let time = |day, hour| Local.with_ymd_and_hms(2026, 12, day, hour, 5, 0).unwrap();
        assert_eq!(moment_at(time(25, 9), time(25, 14)), "09:05");
        assert_eq!(moment_at(time(24, 9), time(25, 14)), "12/24 09:05");
    }
}
