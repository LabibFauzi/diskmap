//! Format angka, parsing argumen, dan helper kecil lain.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DAY: u64 = 86_400;

pub fn human(n: u64) -> String {
    const U: [&str; 6] = ["B", "KB", "MB", "GB", "TB", "PB"];
    let (mut v, mut i) = (n as f64, 0);
    // Batas 999.5 supaya hasil pembulatan tidak pernah lebih dari 3 digit.
    while v >= 999.5 && i < U.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    match i {
        0 => format!("{n} B"),
        _ if v < 99.95 => format!("{v:.1} {}", U[i]),
        _ => format!("{v:.0} {}", U[i]),
    }
}

/// "500", "10K", "1.5GB" -> byte (basis 1024).
pub fn parse_size(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_uppercase();
    let cut = t.find(|c: char| c.is_ascii_alphabetic()).unwrap_or(t.len());
    let mul: u64 = match t[cut..].trim_end_matches('B') {
        "" => 1,
        "K" => 1 << 10,
        "M" => 1 << 20,
        "G" => 1 << 30,
        "T" => 1 << 40,
        _ => return Err(format!("ukuran tidak valid: {s} (contoh: 100M, 1.5G)")),
    };
    match t[..cut].trim().parse::<f64>() {
        Ok(v) if v >= 0.0 && v.is_finite() => Ok((v * mul as f64) as u64),
        _ => Err(format!("ukuran tidak valid: {s} (contoh: 100M, 1.5G)")),
    }
}

/// "30d", "8w", "6mo", "1y", atau angka polos (hari) -> detik.
pub fn parse_age(s: &str) -> Result<u64, String> {
    let t = s.trim().to_ascii_lowercase();
    let cut = t.find(|c: char| !c.is_ascii_digit()).unwrap_or(t.len());
    let days = match &t[cut..] {
        "" | "d" => 1,
        "w" => 7,
        "mo" => 30,
        "y" => 365,
        _ => return Err(format!("umur tidak valid: {s} (contoh: 30d, 6mo, 1y)")),
    };
    t[..cut]
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(days * DAY))
        .ok_or_else(|| format!("umur tidak valid: {s} (contoh: 30d, 6mo, 1y)"))
}

pub fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// Detik unix -> "YYYY-MM-DD" (UTC).
pub fn date(secs: u32) -> String {
    if secs == 0 {
        return "-".into();
    }
    let z = i64::from(secs) / DAY as i64 + 719_468;
    let era = z / 146_097;
    let doe = z % 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

pub fn bar(part: u64, total: u64, width: usize) -> String {
    let n = if total == 0 { 0 } else { (part as f64 / total as f64 * width as f64).round() as usize };
    let n = n.min(width);
    format!("{}{}", "█".repeat(n), "░".repeat(width - n))
}

pub fn pct(part: u64, total: u64) -> f64 {
    if total == 0 { 0.0 } else { part as f64 * 100.0 / total as f64 }
}

/// Argumen pengguna -> path absolut. "C:" dianggap "C:\", bukan cwd di drive itu.
pub fn absolute(p: &Path) -> std::io::Result<PathBuf> {
    let s = p.as_os_str().to_string_lossy();
    if s.len() == 2 && s.ends_with(':') {
        return Ok(PathBuf::from(format!("{s}\\")));
    }
    std::path::absolute(p)
}

/// Path -> UTF-16 berakhiran nol dengan prefix `\\?\` supaya lolos batas 260 karakter.
pub fn wide_long(p: &Path) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    let raw: Vec<u16> = p.as_os_str().encode_wide().collect();
    let has = |s: &str| raw.starts_with(&s.encode_utf16().collect::<Vec<_>>());
    let mut out: Vec<u16> = Vec::with_capacity(raw.len() + 9);
    if has(r"\\?\") || has(r"\\.\") {
        out.extend(&raw);
    } else if has(r"\\") {
        out.extend(r"\\?\UNC".encode_utf16());
        out.extend(&raw[1..]);
    } else {
        out.extend(r"\\?\".encode_utf16());
        out.extend(&raw);
    }
    out.push(0);
    out
}

/// Dibatasi 8: di atas itu NTFS sudah jadi leher botol dan thread cuma saling tunggu.
pub fn threads() -> usize {
    std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(2, 8)
}

/// Map paralel sederhana; urutan hasil sama dengan urutan input.
pub fn par_map<T: Sync, R: Send>(items: &[T], f: impl Fn(&T) -> R + Sync) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let mut all: Vec<(usize, R)> = std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads().min(items.len()))
            .map(|_| {
                s.spawn(|| {
                    let mut out = Vec::new();
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(it) = items.get(i) else { return out };
                        out.push((i, f(it)));
                    }
                })
            })
            .collect();
        hs.into_iter().flat_map(|h| h.join().unwrap()).collect()
    });
    all.sort_unstable_by_key(|x| x.0);
    all.into_iter().map(|x| x.1).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes() {
        assert_eq!(human(0), "0 B");
        assert_eq!(human(999), "999 B");
        assert_eq!(human(1536), "1.5 KB");
        assert_eq!(human(1000 * 1024), "1.0 MB");
        assert_eq!(parse_size("1.5g"), Ok(3 << 29));
        assert_eq!(parse_size("10KB"), Ok(10240));
        assert!(parse_size("abc").is_err());
        assert!(parse_size("-5M").is_err());
    }

    #[test]
    fn ages_and_dates() {
        assert_eq!(parse_age("30"), Ok(30 * DAY));
        assert_eq!(parse_age("6mo"), Ok(180 * DAY));
        assert!(parse_age("5x").is_err());
        assert!(parse_age("d").is_err());
        assert_eq!(date(951_782_400), "2000-02-29");
        assert_eq!(date(1_735_689_599), "2024-12-31");
    }

    #[test]
    fn par_map_keeps_order() {
        let v: Vec<u32> = (0..1000).collect();
        assert_eq!(par_map(&v, |x| x * 2), v.iter().map(|x| x * 2).collect::<Vec<_>>());
        assert!(par_map(&[] as &[u32], |x| *x).is_empty());
    }

    #[test]
    fn drive_letter_is_root() {
        assert_eq!(absolute(Path::new("C:")).unwrap(), PathBuf::from("C:\\"));
    }
}
