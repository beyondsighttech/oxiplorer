//! Zero-allocation reusable-buffer lazy UTF-16 formatters for visible virtual rows.

use crate::model::{
    FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
    FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS,
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_ATTRIBUTE_SYSTEM,
};

/// 100-nanosecond ticks per second in Windows `FILETIME`.
const TICKS_PER_SECOND: u64 = 10_000_000;
/// Seconds per day.
const SECS_PER_DAY: u64 = 86_400;
/// Days between 1601-01-01 (Windows `FILETIME` epoch) and 1970-01-01 (Unix epoch).
const DAYS_1601_TO_1970: i64 = 134_774;

const SIZE_UNITS: [&str; 6] = ["KB", "MB", "GB", "TB", "PB", "EB"];

/// Formats a file size into `out` as UTF-16 (clearing `out` first).
///
/// Directories produce an empty buffer. Byte values `< 1024` render as `"<N> B"`; larger
/// sizes render in binary units (`KB`, `MB`, `GB`, `TB`, `PB`, `EB`) to two decimal places
/// (e.g. `"1.50 MB"`). Allocates zero times once `out` is warmed.
pub fn format_size_utf16(size: u64, is_dir: bool, out: &mut Vec<u16>) {
    out.clear();
    if is_dir {
        return;
    }
    if size < 1024 {
        push_u64_utf16(size, out);
        push_ascii_utf16(" B", out);
        return;
    }

    let mut unit_idx = 0usize;
    let mut divisor: u128 = 1024;
    while unit_idx + 1 < SIZE_UNITS.len() && u128::from(size) >= divisor * 1024 {
        divisor *= 1024;
        unit_idx += 1;
    }

    let mut hundredths = (u128::from(size) * 100 + divisor / 2) / divisor;
    if hundredths >= 102_400 && unit_idx + 1 < SIZE_UNITS.len() {
        divisor *= 1024;
        unit_idx += 1;
        hundredths = (u128::from(size) * 100 + divisor / 2) / divisor;
    }

    let whole = (hundredths / 100) as u64;
    let frac = (hundredths % 100) as u8;

    push_u64_utf16(whole, out);
    out.push(u16::from(b'.'));
    push_two_digits_utf16(frac, out);
    out.push(u16::from(b' '));
    push_ascii_utf16(SIZE_UNITS[unit_idx], out);
}

/// Formats a raw Windows `FILETIME` (100-ns ticks since 1601-01-01 UTC) as
/// `"YYYY-MM-DD HH:MM"` into `out` as UTF-16 (clearing `out` first).
///
/// A zero `FILETIME` produces an empty buffer. Allocates zero times once `out` is warmed.
pub fn format_filetime_utf16(ft: u64, out: &mut Vec<u16>) {
    out.clear();
    if ft == 0 {
        return;
    }

    let total_secs = ft / TICKS_PER_SECOND;
    let days_since_1601 = (total_secs / SECS_PER_DAY) as i64;
    let rem_secs = total_secs % SECS_PER_DAY;
    let hour = (rem_secs / 3600) as u8;
    let minute = ((rem_secs % 3600) / 60) as u8;

    let (year, month, day) = civil_from_days(days_since_1601 - DAYS_1601_TO_1970);

    push_year_utf16(year, out);
    out.push(u16::from(b'-'));
    push_two_digits_utf16(month, out);
    out.push(u16::from(b'-'));
    push_two_digits_utf16(day, out);
    out.push(u16::from(b' '));
    push_two_digits_utf16(hour, out);
    out.push(u16::from(b':'));
    push_two_digits_utf16(minute, out);
}

/// Formats a display type label into `out` as UTF-16 (clearing `out` first).
///
/// - Directories -> `"File folder"`
/// - Files without an extension -> `"File"`
/// - Files with extension `ext` -> `"<EXT> File"` (e.g. `"TXT File"`)
///
/// Allocates zero times once `out` is warmed.
pub fn format_type_utf16(ext: &str, is_dir: bool, out: &mut Vec<u16>) {
    out.clear();
    if is_dir {
        push_ascii_utf16("File folder", out);
        return;
    }
    if ext.is_empty() {
        push_ascii_utf16("File", out);
        return;
    }

    if ext.is_ascii() {
        for &b in ext.as_bytes() {
            out.push(u16::from(b.to_ascii_uppercase()));
        }
    } else {
        let mut buf = [0u16; 2];
        for ch in ext.chars() {
            for upper in ch.to_uppercase() {
                out.extend_from_slice(upper.encode_utf16(&mut buf));
            }
        }
    }
    push_ascii_utf16(" File", out);
}

/// Formats raw Win32 `FILE_ATTRIBUTE_*` flags as compact attribute letters into `out` as
/// UTF-16 (clearing `out` first).
///
/// Flag letters in order: `R` (Read-only), `H` (Hidden), `S` (System), `A` (Archive),
/// `D` (Directory), `L` (Reparse/Link), `O` (Offline/Cloud). Allocates zero times once
/// `out` is warmed.
pub fn format_attrs_utf16(attrs: u32, out: &mut Vec<u16>) {
    out.clear();
    if attrs == 0 {
        return;
    }
    if (attrs & FILE_ATTRIBUTE_READONLY) != 0 {
        out.push(u16::from(b'R'));
    }
    if (attrs & FILE_ATTRIBUTE_HIDDEN) != 0 {
        out.push(u16::from(b'H'));
    }
    if (attrs & FILE_ATTRIBUTE_SYSTEM) != 0 {
        out.push(u16::from(b'S'));
    }
    if (attrs & FILE_ATTRIBUTE_ARCHIVE) != 0 {
        out.push(u16::from(b'A'));
    }
    if (attrs & FILE_ATTRIBUTE_DIRECTORY) != 0 {
        out.push(u16::from(b'D'));
    }
    if (attrs & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        out.push(u16::from(b'L'));
    }
    if (attrs & (FILE_ATTRIBUTE_OFFLINE | FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS)) != 0 {
        out.push(u16::from(b'O'));
    }
}

/// Howard Hinnant's proleptic Gregorian calendar conversion from days since 1970-01-01.
fn civil_from_days(days_since_unix_epoch: i64) -> (u64, u8, u8) {
    let z = days_since_unix_epoch + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u8;
    let year = (y + i64::from(month <= 2)).max(0) as u64;
    (year, month, day)
}

#[inline]
fn push_ascii_utf16(s: &str, out: &mut Vec<u16>) {
    out.extend(s.as_bytes().iter().map(|&b| u16::from(b)));
}

#[inline]
fn push_two_digits_utf16(v: u8, out: &mut Vec<u16>) {
    out.push(u16::from(b'0' + (v / 10) % 10));
    out.push(u16::from(b'0' + v % 10));
}

fn push_year_utf16(year: u64, out: &mut Vec<u16>) {
    if year < 10_000 {
        out.push(u16::from(b'0' + ((year / 1000) % 10) as u8));
        out.push(u16::from(b'0' + ((year / 100) % 10) as u8));
        out.push(u16::from(b'0' + ((year / 10) % 10) as u8));
        out.push(u16::from(b'0' + (year % 10) as u8));
    } else {
        push_u64_utf16(year, out);
    }
}

fn push_u64_utf16(mut value: u64, out: &mut Vec<u16>) {
    if value == 0 {
        out.push(u16::from(b'0'));
        return;
    }
    let mut digits = [0u16; 20];
    let mut pos = digits.len();
    while value > 0 {
        pos -= 1;
        digits[pos] = u16::from(b'0' + (value % 10) as u8);
        value /= 10;
    }
    out.extend_from_slice(&digits[pos..]);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{
        FILE_ATTRIBUTE_ARCHIVE, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_HIDDEN,
        FILE_ATTRIBUTE_OFFLINE, FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_ATTRIBUTE_SYSTEM,
    };

    fn utf16_to_string(buf: &[u16]) -> String {
        String::from_utf16(buf).expect("valid UTF-16")
    }

    #[test]
    fn test_lazy_utf16_formatters() {
        let mut buf = Vec::with_capacity(64);

        // Sizes
        format_size_utf16(1_572_864, false, &mut buf);
        assert_eq!(utf16_to_string(&buf), "1.50 MB");

        format_size_utf16(0, false, &mut buf);
        assert_eq!(utf16_to_string(&buf), "0 B");

        format_size_utf16(4096, true, &mut buf);
        assert_eq!(utf16_to_string(&buf), "");

        format_size_utf16(1024, false, &mut buf);
        assert_eq!(utf16_to_string(&buf), "1.00 KB");

        format_size_utf16(1_048_575, false, &mut buf);
        assert_eq!(utf16_to_string(&buf), "1.00 MB");

        format_size_utf16(u64::MAX, false, &mut buf);
        assert_eq!(utf16_to_string(&buf), "16.00 EB");

        // FILETIME
        format_filetime_utf16(0, &mut buf);
        assert_eq!(utf16_to_string(&buf), "");

        // 1970-01-01 00:00:00 UTC in Windows FILETIME (100-ns ticks since 1601-01-01).
        let unix_epoch_ft: u64 = 116_444_736_000_000_000;
        format_filetime_utf16(unix_epoch_ft, &mut buf);
        assert_eq!(utf16_to_string(&buf), "1970-01-01 00:00");

        // 2024-02-29 14:35:00 UTC (leap day)
        let leap_day_unix_secs: u64 = 19_782 * 86_400 + 14 * 3600 + 35 * 60;
        let leap_day_ft = unix_epoch_ft + leap_day_unix_secs * 10_000_000;
        format_filetime_utf16(leap_day_ft, &mut buf);
        assert_eq!(utf16_to_string(&buf), "2024-02-29 14:35");

        // Types
        format_type_utf16("txt", false, &mut buf);
        assert_eq!(utf16_to_string(&buf), "TXT File");

        format_type_utf16("", true, &mut buf);
        assert_eq!(utf16_to_string(&buf), "File folder");

        format_type_utf16("v2", true, &mut buf);
        assert_eq!(utf16_to_string(&buf), "File folder");

        format_type_utf16("", false, &mut buf);
        assert_eq!(utf16_to_string(&buf), "File");

        // Attributes
        format_attrs_utf16(0, &mut buf);
        assert_eq!(utf16_to_string(&buf), "");

        let all_attrs = FILE_ATTRIBUTE_READONLY
            | FILE_ATTRIBUTE_HIDDEN
            | FILE_ATTRIBUTE_SYSTEM
            | FILE_ATTRIBUTE_ARCHIVE
            | FILE_ATTRIBUTE_DIRECTORY
            | FILE_ATTRIBUTE_REPARSE_POINT
            | FILE_ATTRIBUTE_OFFLINE;
        format_attrs_utf16(all_attrs, &mut buf);
        assert_eq!(utf16_to_string(&buf), "RHSADLO");

        // Buffer reuse check: capacity must not grow after warming.
        let cap_before = buf.capacity();
        for _ in 0..100 {
            format_size_utf16(1_572_864, false, &mut buf);
            format_filetime_utf16(leap_day_ft, &mut buf);
            format_type_utf16("pdf", false, &mut buf);
            format_attrs_utf16(all_attrs, &mut buf);
        }
        assert_eq!(buf.capacity(), cap_before);
    }
}
