//! Conversions between UTC `FILETIME` values, local wall-clock time and [`SystemTime`].

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{
    FileTimeToSystemTime, SystemTimeToFileTime, SystemTimeToTzSpecificLocalTime,
    TzSpecificLocalTimeToSystemTime,
};

const TICKS_PER_SECOND: u64 = 10_000_000;
const UNIX_EPOCH_TICKS: u64 = 116_444_736_000_000_000;

fn split_ticks(ticks: u64) -> FILETIME {
    FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    }
}

fn join_ticks(time: FILETIME) -> u64 {
    (u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)
}

/// Converts a UTC `FILETIME` to local calendar time, using the offset valid on that date.
#[must_use]
pub fn local_calendar(utc_ft: u64) -> Option<SYSTEMTIME> {
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    unsafe {
        FileTimeToSystemTime(&split_ticks(utc_ft), &mut utc).ok()?;
        SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).ok()?;
    }
    Some(local)
}

/// Converts local calendar time to a UTC `FILETIME`, using the offset valid on that date.
#[must_use]
pub fn utc_from_local_calendar(local: &SYSTEMTIME) -> Option<u64> {
    let mut utc = SYSTEMTIME::default();
    let mut ticks = FILETIME::default();
    unsafe {
        TzSpecificLocalTimeToSystemTime(None, local, &mut utc).ok()?;
        SystemTimeToFileTime(&utc, &mut ticks).ok()?;
    }
    Some(join_ticks(ticks))
}

/// Converts a UTC `FILETIME` to a local `FILETIME`; `0` and unrepresentable values are unchanged.
#[must_use]
pub fn utc_filetime_to_local(utc_ft: u64) -> u64 {
    if utc_ft == 0 {
        return 0;
    }
    let mut ticks = FILETIME::default();
    match local_calendar(utc_ft) {
        Some(local) if unsafe { SystemTimeToFileTime(&local, &mut ticks) }.is_ok() => {
            join_ticks(ticks)
        }
        _ => utc_ft,
    }
}

/// Converts a UTC `FILETIME` to [`SystemTime`].
#[must_use]
pub fn system_time_from_filetime(utc_ft: u64) -> Option<SystemTime> {
    let ticks = utc_ft.checked_sub(UNIX_EPOCH_TICKS)?;
    UNIX_EPOCH.checked_add(Duration::new(
        ticks / TICKS_PER_SECOND,
        (ticks % TICKS_PER_SECOND) as u32 * 100,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_conversion_round_trips_in_both_halves_of_the_year() {
        for unix in [1_736_942_400u64, 1_752_580_800] {
            let ft = unix * TICKS_PER_SECOND + UNIX_EPOCH_TICKS;
            let local = local_calendar(ft).unwrap();
            assert_eq!(utc_from_local_calendar(&local), Some(ft));
            assert_eq!(
                system_time_from_filetime(ft),
                Some(UNIX_EPOCH + Duration::from_secs(unix))
            );
        }
        assert_eq!(utc_filetime_to_local(0), 0);
    }
}
