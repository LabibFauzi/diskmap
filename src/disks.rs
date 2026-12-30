//! Info volume dan disk fisik. Semua query di sini jalan tanpa admin.

use crate::util::{bar, human, pct};
use std::fmt::Write;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::DeviceIoControl;

const IOCTL_STORAGE_QUERY_PROPERTY: u32 = 0x002D_1400;
const IOCTL_DISK_GET_DRIVE_GEOMETRY_EX: u32 = 0x0007_00A0;
const IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS: u32 = 0x0056_0000;

pub struct Volume {
    pub root: String,
    pub label: String,
    pub fs: String,
    pub kind: &'static str,
    pub total: u64,
    pub free: u64,
    pub disk: Option<u32>,
}

fn wz(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn from_wz(b: &[u16]) -> String {
    String::from_utf16_lossy(&b[..b.iter().position(|&c| c == 0).unwrap_or(b.len())])
}

struct Dev(HANDLE);

impl Dev {
    /// Akses 0: cukup untuk query metadata, tidak bisa membaca/menulis isi disk.
    fn open(path: &str) -> Option<Self> {
        let share = FILE_SHARE_READ | FILE_SHARE_WRITE;
        let h = unsafe { CreateFileW(wz(path).as_ptr(), 0, share, null(), OPEN_EXISTING, 0, null_mut()) };
        (h != INVALID_HANDLE_VALUE).then_some(Self(h))
    }
    fn ioctl(&self, code: u32, input: &[u32], cap: usize) -> Option<Vec<u8>> {
        let (mut out, mut got) = (vec![0u8; cap], 0u32);
        let ok = unsafe {
            DeviceIoControl(
                self.0, code, input.as_ptr().cast(), size_of_val(input) as u32,
                out.as_mut_ptr().cast(), cap as u32, &mut got, null_mut(),
            )
        };
        out.truncate(got as usize);
        (ok != 0).then_some(out)
    }
}

impl Drop for Dev {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn u32_at(b: &[u8], o: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(o..o + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], o: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(o..o + 8)?.try_into().ok()?))
}

pub fn volumes() -> Vec<Volume> {
    let mask = unsafe { GetLogicalDrives() };
    (0..26u8).filter(|i| mask >> i & 1 == 1).filter_map(|i| volume(char::from(b'A' + i))).collect()
}

fn volume(letter: char) -> Option<Volume> {
    let root = format!("{letter}:\\");
    let w = wz(&root);
    let kind = match unsafe { GetDriveTypeW(w.as_ptr()) } {
        2 => "removable",
        3 => "lokal",
        4 => "network",
        5 => "optik",
        6 => "ramdisk",
        _ => return None,
    };
    let (mut avail, mut total, mut free) = (0, 0, 0);
    if unsafe { GetDiskFreeSpaceExW(w.as_ptr(), &mut avail, &mut total, &mut free) } == 0 {
        return None; // card reader kosong, dsb.
    }
    let (mut label, mut fs) = ([0u16; 261], [0u16; 261]);
    unsafe {
        GetVolumeInformationW(w.as_ptr(), label.as_mut_ptr(), 261, null_mut(), null_mut(), null_mut(), fs.as_mut_ptr(), 261)
    };
    let disk = Dev::open(&format!(r"\\.\{letter}:"))
        .and_then(|d| d.ioctl(IOCTL_VOLUME_GET_VOLUME_DISK_EXTENTS, &[], 1024))
        .and_then(|b| u32_at(&b, 8));
    Some(Volume { root, label: from_wz(&label), fs: from_wz(&fs), kind, total, free, disk })
}

pub struct Disk {
    pub id: u32,
    pub model: String,
    pub bus: &'static str,
    pub ssd: Option<bool>,
    pub size: u64,
    pub nvme: Option<Nvme>,
}

/// Subset NVMe SMART / Health Information (log page 02h).
#[derive(Debug, PartialEq)]
pub struct Nvme {
    pub warning: u8,
    pub temp_c: i32,
    pub spare: u8,
    pub spare_min: u8,
    pub used: u8,
    pub read: u64,
    pub written: u64,
    pub cycles: u64,
    pub hours: u64,
    pub unsafe_off: u64,
    pub media_err: u64,
}

fn parse_nvme(b: &[u8]) -> Option<Nvme> {
    let unit = |o| u64_at(b, o).map(|v| v.saturating_mul(512_000));
    let n = Nvme {
        warning: *b.first()?,
        temp_c: i32::from(u16::from_le_bytes([*b.get(1)?, *b.get(2)?])) - 273,
        spare: *b.get(3)?,
        spare_min: *b.get(4)?,
        used: *b.get(5)?,
        read: unit(32)?,
        written: unit(48)?,
        cycles: u64_at(b, 112)?,
        hours: u64_at(b, 128)?,
        unsafe_off: u64_at(b, 144)?,
        media_err: u64_at(b, 160)?,
    };
    (n.temp_c > -273).then_some(n) // semua nol = driver tidak mengisi data
}

pub fn disks() -> Vec<Disk> {
    (0..32).filter_map(disk).collect()
}

fn disk(id: u32) -> Option<Disk> {
    let d = Dev::open(&format!(r"\\.\PhysicalDrive{id}"))?;
    let desc = d.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &[0, 0, 0], 1024)?;
    let text = |o: usize| {
        let off = u32_at(&desc, o).unwrap_or(0) as usize;
        let s = desc.get(off..).filter(|_| off > 0).unwrap_or(&[]);
        let end = s.iter().position(|&c| c == 0).unwrap_or(s.len());
        String::from_utf8_lossy(&s[..end]).trim().to_string()
    };
    let bus = match u32_at(&desc, 28)? {
        1 => "SCSI",
        3 => "ATA",
        7 => "USB",
        8 => "RAID",
        10 => "SAS",
        11 => "SATA",
        12 | 13 => "SD/MMC",
        14 | 15 => "Virtual",
        17 => "NVMe",
        19 => "UFS",
        _ => "?",
    };
    let ssd = d.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &[7, 0, 0], 12).and_then(|b| b.get(8).map(|&x| x == 0));
    let size = d.ioctl(IOCTL_DISK_GET_DRIVE_GEOMETRY_EX, &[], 256).and_then(|b| u64_at(&b, 24)).unwrap_or(0);
    // 49/50 = properti protocol-specific adapter/device; 3 = NVMe, 2 = log page, 2 = SMART.
    let nvme = [50, 49].into_iter().find_map(|prop| {
        let b = d.ioctl(IOCTL_STORAGE_QUERY_PROPERTY, &[prop, 0, 3, 2, 2, 0, 40, 512, 0, 0, 0, 0], 560)?;
        parse_nvme(b.get(8 + u32_at(&b, 24)? as usize..)?)
    });
    Some(Disk { id, model: format!("{} {}", text(12), text(16)).trim().into(), bus, ssd, size, nvme })
}

pub fn report() -> String {
    let mut o = String::from("VOLUME\n");
    for v in volumes() {
        let used = v.total - v.free;
        let p = pct(used, v.total).round();
        let note = if p >= 95.0 { "  KRITIS" } else if p >= 85.0 { "  mulai penuh" } else { "" };
        let disk = v.disk.map_or(String::new(), |d| format!("disk {d}"));
        let _ = writeln!(
            o, "  {:<4}{} {p:>3.0}%  {:>8} / {:<8} sisa {:<8} {:<6} {:<9} {disk:<7} {}{note}",
            v.root, bar(used, v.total, 24), human(used), human(v.total), human(v.free), v.fs, v.kind, v.label
        );
    }
    o.push_str("\nDISK FISIK\n");
    for d in disks() {
        let t = match d.ssd {
            Some(true) => "SSD",
            Some(false) => "HDD",
            None => "",
        };
        let _ = writeln!(o, "  [{}] {}  {} {t}  {}", d.id, d.model, d.bus, human(d.size));
        match d.nvme {
            Some(n) => {
                let bad = n.warning != 0 || n.media_err > 0 || n.used >= 100 || n.spare < n.spare_min;
                let state = if bad { "PERLU PERHATIAN, segera backup" } else { "baik" };
                let _ = writeln!(
                    o, "      kesehatan: {state} | umur terpakai {}% | suhu {}°C | cadangan {}% (min {}%)\n      ditulis {} | dibaca {} | nyala {} jam, {} kali | mati paksa {} | error media {}",
                    n.used, n.temp_c, n.spare, n.spare_min, human(n.written), human(n.read), n.hours, n.cycles, n.unsafe_off, n.media_err
                );
            }
            None => o.push_str("      data kesehatan NVMe tidak tersedia untuk disk ini\n"),
        }
    }
    o
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn system_volume_is_listed() {
        let sys = std::env::var("SystemDrive").unwrap();
        let v = volumes().into_iter().find(|v| v.root.starts_with(&sys)).unwrap();
        assert!(v.total > 0 && v.free <= v.total);
    }

    #[test]
    fn nvme_log_layout() {
        let mut b = vec![0u8; 512];
        assert_eq!(parse_nvme(&b), None);
        b[1..3].copy_from_slice(&313u16.to_le_bytes());
        (b[3], b[4], b[5]) = (100, 10, 7);
        b[48] = 2;
        b[128] = 9;
        let n = parse_nvme(&b).unwrap();
        assert_eq!((n.temp_c, n.used, n.written, n.hours), (40, 7, 1_024_000, 9));
        assert_eq!(parse_nvme(&b[..100]), None);
    }
}
