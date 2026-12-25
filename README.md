# Ruztpi APK Manager (`rapk`)

Pengelola paket `apk` ringan untuk Raspberry Pi 1 (Alpine Linux armhf, X11, render CPU). Menampilkan
paket dari [apkrepo](https://github.com/dev-sutriadi/apkrepo) (aplikasi Ruztpi) dan dari repo umum
Alpine, lalu memasang, menghapus, dan memperbaruinya.

![Tampilan](docs/tampilan.png)

## Fitur

- **Ruztpi**: aplikasi dari apkrepo. **Alpine**: paket dari repo Alpine yang aktif di
  `/etc/apk/repositories` (main, community). **Terpasang** dan **Pembaruan**.
- Pencarian nama dan keterangan. Paket pendukung Alpine (`-doc`, `-dev`, `-lang`, ...) disembunyikan
  kecuali dicentang.
- Centang beberapa paket, juga dari tab atau pencarian yang berbeda, lalu pasang atau hapus sekaligus.
- Sebelum mengubah apa pun, `rapk` menjalankan simulasi `apk` dan menampilkan paket yang akan dipasang,
  diperbarui, dan dihapus, serta ukuran unduhannya.
- Paket inti sistem (`musl`, `busybox`, `apk-tools`, `sudo`, `xorg-server`, ...) tidak bisa dihapus dari sini.
- Bahasa Indonesia; Inggris bila `LANG` diawali `en`.

## Memasang

Dengan [apkrepo sudah terpasang](https://github.com/dev-sutriadi/apkrepo#memakai-repo-ini-di-raspberry-pi):

```sh
sudo apk update
sudo apk add rapk
```

Membutuhkan `font-dejavu` dan `sudo` (pengguna harus boleh memakai `sudo`).

## Tombol keyboard

| Tombol | Fungsi |
|---|---|
| Ketik langsung | Mencari |
| Panah, PgUp/PgDn, Home/End | Memilih paket |
| Enter | Memasang atau memperbarui paket yang dicentang, atau paket terpilih |
| Insert (atau Spasi saat pencarian kosong) | Mencentang paket terpilih |
| Tab, Shift+Tab | Pindah tab |
| F5 | Perbarui daftar (`apk update`) |
| Esc | Kosongkan pencarian, lalu hapus centang, lalu tutup |

## Cara kerja

Daftar dibaca langsung dari `APKINDEX` yang sudah diunduh `apk` dan dari basis data paket terpasang,
tanpa hak root. Perubahan dijalankan lewat `sudo rapk --helper`, yang hanya menerima `update`,
`upgrade`, `add <nama>...`, dan `del <nama>...`. Kata sandi dikirim lewat masukan standar `sudo` dan
tidak pernah ditulis ke berkas. Bila "Ingat selama aplikasi terbuka" dicentang, kata sandi disimpan di
memori sampai jendela ditutup atau `sudo` menolaknya. Bila jendela tertutup di tengah proses, `apk` tetap diselesaikan.

## Membangun

```sh
rustup target add arm-unknown-linux-musleabihf
cargo test
cargo build --release --target arm-unknown-linux-musleabihf
```

Versi dinaikkan di `Cargo.toml`; GitHub Actions membuat tag dan rilisnya saat masuk `main`. Resep APK ada
di apkrepo. Ikon mengikuti `DESIGN.md` di [oldraspi-desktop](https://github.com/dev-sutriadi/oldraspi-desktop).

Lisensi: MIT.
