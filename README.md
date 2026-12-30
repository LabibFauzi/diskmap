# Diskmap

Alat kelola disk untuk Windows: cari tahu ke mana ruang disk habis, bersihkan dengan aman, dan cek kesehatan SSD. Satu file `.exe` sekitar 1,3 MB, tanpa instalasi, tanpa internet, dan tanpa proses latar.

## Pasang

```powershell
cargo install --git https://github.com/LabibFauzi/diskmap
```

## Pakai

| Perintah | Fungsi |
|---|---|
| `diskmap ui` / `diskmap ui C:` | **Dashboard**: peta disk, semua file, aplikasi terpasang, saran pembersihan |
| `diskmap` / `diskmap D:` | Penjelajah interaktif di terminal |
| `diskmap drives` | Kapasitas volume, kesehatan/suhu/umur SSD NVMe |
| `diskmap scan C:` | Folder boros, file terbesar, jenis file, umur data |
| `diskmap find D: --min 500M --older 1y --ext mp4,iso` | Cari file |
| `diskmap dupes D:\foto` | File kembar (BLAKE3) |
| `diskmap track C:` | Folder yang membengkak sejak `track` sebelumnya |
| `diskmap clean` | Temp, cache browser/shader, crash dump. `--only paket,bin` untuk pilih sendiri |
| `diskmap dev D:\projects` | `node_modules`, `target`, `venv` dari proyek yang lama tak disentuh |

Tombol di mode interaktif tertulis di baris bawah layar.

## Dashboard

- **Ringkasan**: apa yang bisa dibersihkan sekarang, lalu peta disk. Luas kotak = ukuran, warna = umur. Makin menyala, makin banyak isinya yang tidak diubah lebih dari 6 bulan. Klik folder untuk masuk, klik file untuk melihat pilihannya.
- **Semua file**: cari dan saring menurut jenis, ukuran, dan umur.
- **Aplikasi**: program desktop dan Microsoft Store beserta ukuran foldernya. Uninstall lewat Settings Windows.
- **Bersihkan**: *aman* (cache, dibuat ulang otomatis), *periksa dulu* (installer lama, file besar lama, dependensi proyek lama), dan *lewat aplikasinya* (Docker, WSL, hibernasi, emulator Android; diskmap hanya memberi perintahnya).

Klik ganda `diskmap.exe` langsung membuka dashboard. Tekan `/` untuk mencari, dan tombol Back untuk kembali. Item yang dilindungi tidak bisa dicentang.

Jendelanya memakai Edge, atau browser bawaan bila Edge tidak ada. Servernya hanya mendengarkan di `127.0.0.1`, meminta token acak di setiap panggilan, dan mati sendiri beberapa detik setelah jendela ditutup.

## Keamanan

- `dupes`, `clean`, dan `dev` hanya simulasi sampai diberi `--apply`, dan tetap minta konfirmasi (kecuali `--yes`).
- Mode interaktif, `dupes`, dan pilihan file di dashboard memindahkan ke **Recycle Bin**, jadi ruangnya baru lega setelah Recycle Bin dikosongkan. `clean`, `dev`, dan padanannya di dashboard menghapus **permanen**, karena isinya bisa dibuat ulang.
- Dashboard selalu menampilkan daftar yang akan dihapus dan meminta persetujuan dulu.
- `node_modules` dan sejenisnya di dalam folder aplikasi (AppData, Program Files, `.vscode`, Anaconda, dll.) tidak pernah dianggap proyek.
- Mode interaktif, `dupes`, dan `dev` menolak menghapus Windows, Program Files, root drive, dan folder utama profil.
- Junction/symlink tidak pernah diikuti. File OneDrive yang hanya ada di cloud tidak dibaca saat mencari kembaran.
- `dupes` membandingkan ulang isi file tepat sebelum menghapus.

## Batasan

- Tanpa admin, sebagian folder sistem tidak terbaca; jumlahnya selalu dilaporkan.
- Hardlink dihitung di setiap lokasinya, jadi `C:\Windows` (WinSxS) terlihat lebih besar dari aslinya.
- Data kesehatan hanya untuk SSD NVMe, belum SATA.
- Tutup browser sebelum `clean`, karena cache yang sedang dipakai dilewati.

## Cara kerja

`src/scan.rs` membaca tiap folder lewat satu handle (`FileFullDirectoryInfo`), sehingga ukuran di disk didapat tanpa membuka file. Kerja dibagi ke beberapa thread, lalu hasilnya disusun dalam satu array rata.

## Lisensi

[MIT](LICENSE)
