//! Cari file kembar: ukuran -> hash potongan awal+akhir -> hash penuh BLAKE3.

use crate::scan::{CLOUD, Tree};
use crate::util::par_map;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::hash::Hash;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::windows::io::AsRawHandle;
use windows_sys::Win32::Storage::FileSystem::{BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle};

const EDGE: u64 = 16 * 1024;

pub struct Group {
    /// Ukuran tiap file.
    pub len: u64,
    /// Diurutkan dari yang paling lama; elemen pertama yang disarankan disimpan.
    pub files: Vec<u32>,
}

impl Group {
    pub fn waste(&self) -> u64 {
        self.len * (self.files.len() as u64 - 1)
    }
}

type Id = (u32, u64);

fn edges(t: &Tree, i: u32) -> io::Result<(Id, [u8; 32])> {
    let mut f = File::open(crate::fsops::long(&t.path(i)))?;
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    if unsafe { GetFileInformationByHandle(f.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let id = (info.dwVolumeSerialNumber, u64::from(info.nFileIndexHigh) << 32 | u64::from(info.nFileIndexLow));
    let len = t.node(i).len;
    let mut h = blake3::Hasher::new();
    io::copy(&mut (&mut f).take(EDGE), &mut h)?;
    if len > 2 * EDGE {
        f.seek(SeekFrom::End(-(EDGE as i64)))?;
    }
    io::copy(&mut f.take(EDGE), &mut h)?;
    Ok((id, *h.finalize().as_bytes()))
}

fn full(t: &Tree, i: u32) -> io::Result<[u8; 32]> {
    let mut f = File::open(crate::fsops::long(&t.path(i)))?;
    let (mut h, mut buf, mut n) = (blake3::Hasher::new(), vec![0; 256 * 1024], 0);
    loop {
        match f.read(&mut buf)? {
            0 => break,
            k => {
                h.update(&buf[..k]);
                n += k as u64;
            }
        }
    }
    // Berubah sejak scan: jangan dianggap kembar.
    if n != t.node(i).len {
        return Err(io::Error::other("berubah"));
    }
    Ok(*h.finalize().as_bytes())
}

fn split<K: Hash + Eq>(items: impl Iterator<Item = (K, u32)>) -> HashMap<K, Vec<u32>> {
    let mut m: HashMap<K, Vec<u32>> = HashMap::new();
    items.for_each(|(k, i)| m.entry(k).or_default().push(i));
    m.retain(|_, v| v.len() > 1);
    m
}

pub fn find(t: &Tree, min: u64) -> Vec<Group> {
    let min = min.max(1);
    let by_len = split(t.files().filter(|&i| t.node(i).len >= min && t.node(i).flags & CLOUD == 0).map(|i| (t.node(i).len, i)));

    let cand: Vec<u32> = by_len.into_values().flatten().collect();
    let part = par_map(&cand, |&i| edges(t, i).ok());
    let mut seen = HashSet::new();
    let by_edge = split(cand.iter().zip(part).filter_map(|(&i, r)| {
        let (id, h) = r?;
        // Hardlink ke data yang sama tidak memakan ruang tambahan.
        seen.insert(id).then_some(((t.node(i).len, h), i))
    }));

    // File kecil sudah terbaca utuh di tahap potongan.
    let (small, big): (Vec<_>, Vec<_>) = by_edge.into_iter().partition(|((len, _), _)| *len <= 2 * EDGE);
    let mut groups: Vec<(u64, Vec<u32>)> = small.into_iter().map(|((l, _), v)| (l, v)).collect();
    let cand: Vec<u32> = big.into_iter().flat_map(|(_, v)| v).collect();
    let hashes = par_map(&cand, |&i| full(t, i).ok());
    let by_full = split(cand.iter().zip(hashes).filter_map(|(&i, h)| Some(((t.node(i).len, h?), i))));
    groups.extend(by_full.into_iter().map(|((l, _), v)| (l, v)));

    let mut out: Vec<Group> = groups
        .into_iter()
        .map(|(len, mut files)| {
            files.sort_by_cached_key(|&i| (t.node(i).mtime, t.path(i)));
            Group { len, files }
        })
        .collect();
    out.sort_by_key(|g| std::cmp::Reverse((g.waste(), g.files[0])));
    out
}

/// Pastikan lagi, tepat sebelum menghapus, bahwa `dup` masih identik dengan `keep`.
pub fn still_same(t: &Tree, keep: u32, dup: u32) -> bool {
    matches!((full(t, keep), full(t, dup)), (Ok(a), Ok(b)) if a == b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scan::{Progress, scan};
    use crate::testdir::TestDir;

    #[test]
    fn finds_only_true_duplicates() {
        let d = TestDir::new("dupes");
        let mut big = vec![7u8; 200_000];
        d.write("a.bin", &big);
        d.write("sub/b.bin", &big);
        big[100_000] = 8; // beda hanya di tengah: lolos hash potongan
        d.write("c.bin", &big);
        d.write("s1", b"halo");
        d.write("s2", b"halo");
        d.write("s3", b"hola");
        d.write("e1", b"");
        d.write("e2", b"");
        // 20 KB: potongan awal & akhir saling menyambung, beda di byte terakhir
        let mut m = vec![1u8; 20_000];
        d.write("m1", &m);
        m[19_999] = 2;
        d.write("m2", &m);
        std::fs::hard_link(d.path().join("m1"), d.path().join("m1-link")).unwrap();

        let t = scan(d.path(), 2, &Progress::default()).unwrap();
        let g = find(&t, 1);
        assert_eq!(g.iter().map(|g| (g.len, g.files.len())).collect::<Vec<_>>(), [(200_000, 2), (4, 2)]);
        assert_eq!(find(&t, 1000).len(), 1);
        let (keep, dup) = (g[0].files[0], g[0].files[1]);
        assert!(still_same(&t, keep, dup));
        std::fs::write(t.path(dup), vec![9u8; 200_000]).unwrap();
        assert!(!still_same(&t, keep, dup));
    }
}
