<div align="center">

# LegaxyyFPS

**Overlay FPS, Suhu, Watt Riil & Tracker Biaya Listrik PLN — Native Rust untuk Windows**

*Single binary ~840 KB · ~7.8 MB RAM · Zero `.NET` · Zero `WebView2`/Chromium · 100% Lokal & Gratis*

[![Release](https://img.shields.io/github/v/release/Azizaac/Legaxyy-FPS?style=flat-square&color=2d81ff&label=Release)](https://github.com/Azizaac/Legaxyy-FPS/releases/latest)
[![Rust](https://img.shields.io/badge/Rust-Native%20Win32-e8845a?style=flat-square&logo=rust&logoColor=white)](Cargo.toml)
[![Platform](https://img.shields.io/badge/Windows-10%20%2F%2011%20x64-2fd39c?style=flat-square)](https://github.com/Azizaac/Legaxyy-FPS/releases/latest)
[![Website](https://img.shields.io/badge/Website-fps.legaxyy.my.id-0d0f13?style=flat-square)](https://fps.legaxyy.my.id)

[**Download v1.3.3 (.exe)**](https://github.com/Azizaac/Legaxyy-FPS/releases/latest) · [**Website**](https://fps.legaxyy.my.id) · [**Changelog & Releases**](https://github.com/Azizaac/Legaxyy-FPS/releases) · [**Versi C# Lama (`legacy-csharp`)**](https://github.com/Azizaac/Legaxyy-FPS/tree/legacy-csharp)

</div>

---

## Kenapa Versi Rust?

**LegaxyyFPS v1.3.3** adalah rewrite penuh ke **Rust native Windows** tanpa `.NET runtime` dan tanpa `WebView2`/Chromium. Semua aset (`dashboard.html`, ikon tray, `hardware_power.json`, dan modul PawnIO) sudah tertanam langsung di dalam **satu file `.exe`**.

| Aspek | Versi C# Lama (`legacy-csharp`) | LegaxyyFPS Rust (`v1.3.3`) |
| :--- | :--- | :--- |
| **Ukuran Binary / Installer** | ~89.4 MB (bundle `.NET`) | **~840 KB** single `.exe` |
| **Penggunaan RAM** | Ratusan MB (`.NET` + WebView2) | **~7.8 MB Private** (~21 MB Working Set) |
| **Runtime Tambahan** | `.NET` + `WebView2` | **Tidak perlu** (Zero dependency) |
| **Sensor CPU Native** | Butuh HWiNFO64 / wrapper | **PawnIO Kernel** (AMD & Intel) + auto-detect HWiNFO64 |
| **Dashboard & Stream** | Lokal `127.0.0.1:8766` | Lokal + **STREAM Big-Font**, **9:16 Portrait**, **`?obs=1` Transparan** |

> *Pengukuran dilakukan di Windows 11, AMD Ryzen 5 7500F + Radeon RX 9070 XT.*

---

## Fitur Utama

### 1. Sensor Hardware Native (Tanpa Wajib HWiNFO64)
- **AMD GPU (`amdadlx64.dll` / ADLX)**: Core Temp, Hotspot Temp, Total Board Power (Watt riil), Load, Core/VRAM Clock, Fan RPM, VRAM Used/Total.
- **NVIDIA GPU (`nvml.dll` / NVML)**: Temp, Power (Watt riil), Load, Core/Memory Clock, VRAM Used/Total.
- **PawnIO Kernel Driver**: Membaca suhu CPU & RAPL Package Watt secara native untuk AMD Ryzen (Zen Family 17h–1Ah) & Intel Core.
- **HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`)**: Otomatis terdeteksi jika HWiNFO64 sedang aktif (menambahkan PSU Watt riil, GPU Memory Temp, dll).
- **Win32 Native**: CPU Load (`GetSystemTimes`), CPU Clock (`CallNtPowerInformation`), RAM fisik (`GlobalMemoryStatusEx`), serta deteksi otomatis Desktop/Laptop.

### 2. RTSS In-Game FPS & 5 Gaya OSD
- Membaca **FPS, Frametime (ms), 1% Low, dan 0.1% Low** langsung dari `RTSSSharedMemoryV2` (akurat termasuk saat memakai Frame Generation FSR 3 / DLSS FG).
- **5 Gaya OSD Siap Pakai**: `FullAllInOne`, `VerticalList`, `StackedBlock`, `HorizontalBar`, dan `Minimal`.
- Kustomisasi penuh dari dashboard lokal: **posisi 9-grid**, koordinat X/Y, **slider ukuran font**, background transparan/gelap, dan toggle per-metrik.
- Otomatis membersihkan slot RTSS saat aplikasi ditutup atau OSD dimatikan.

### 3. Watt Riil & Tracker Biaya Listrik PLN
- Perhitungan daya hybrid: memprioritaskan pembacaan Watt riil (GPU/CPU/PSU) dan melengkapi komponen lain (RAM, Storage, Platform, efisiensi PSU) memakai kurva TDP non-linear di `assets/hardware_power.json` (mendukung hingga RX 9070 XT, Ryzen 7000/9000, dan RTX 50-series).
- Akumulasi **kWh & biaya Rupiah PLN** harian serta siklus tagihan bulanan sesuai golongan tarif PLN Indonesia (900 VA, 1300 VA, 2200 VA, dst).
- Tersimpan aman (atomic write) di `%LocalAppData%\LegaxyyFPS\energy_log.json` — **kompatibel langsung** dengan histori versi C# sebelumnya.

### 4. Dashboard Lokal & Mode OBS / TikTok LIVE
- Jalan 100% offline di `http://127.0.0.1:8766` (HTTP + WebSocket lokal, **0 byte outbound**, tanpa login & tanpa iklan).
- **Mode `STREAM` Big-Font**: Dirancang khusus agar angka FPS, suhu, Watt, dan biaya PLN tetap tajam dan terbaca di layar HP penonton TikTok LIVE / Shorts / Reels.
- **Mode `9:16` Portrait** & **OBS Transparent (`http://127.0.0.1:8766/?obs=1`)**: Langsung tempel sebagai OBS Browser Source.

### 5. System Tray Native Win32
- Klik kanan ikon tray untuk: **Buka Dashboard**, **Toggle RTSS OSD**, **Ganti Gaya OSD**, **Auto-Startup Windows**, dan **Keluar**.

---

## Cara Download & Pakai

1. **Siapkan RivaTuner (RTSS)**
   Pastikan **RivaTuner Statistics Server (RTSS)** (bisa lewat instalasi MSI Afterburner) sudah terpasang dan aktif agar overlay FPS tampil di dalam game.
2. **Download `LegaxyyFPS.exe`**
   Unduh versi terbaru di halaman [**Releases**](https://github.com/Azizaac/Legaxyy-FPS/releases/latest) atau [fps.legaxyy.my.id](https://fps.legaxyy.my.id).
3. **Verifikasi SHA-256 (Disarankan)**
   ```powershell
   certutil -hashfile LegaxyyFPS.exe SHA256
   ```
   Cocokkan hasilnya dengan file `SHA256SUMS.txt` di halaman Release. Jika muncul peringatan Windows SmartScreen (*Windows protected your PC*), klik **More info → Run anyway** setelah hash cocok.
4. **Jalankan & Atur di Dashboard**
   - Jalankan `LegaxyyFPS.exe` (muncul di System Tray).
   - Klik kanan ikon tray → **Buka Dashboard** (`http://127.0.0.1:8766`).
   - Atur **Tarif PLN** dan **Pengaturan OSD** sesuai selera, lalu langsung main game!

---

## Opsi CLI

```powershell
# Jalankan di system tray (default)
.\LegaxyyFPS.exe

# Jalankan + langsung buka dashboard di browser default
.\LegaxyyFPS.exe --open

# Cetak snapshot sensor sekali di terminal (untuk debug/diagnostik)
.\LegaxyyFPS.exe --once
```

---

## Build dari Source

Prasyarat: **Rust toolchain (`stable-x86_64-pc-windows-msvc`)** di Windows 10/11 64-bit.

```powershell
# Clone repository
git clone https://github.com/Azizaac/Legaxyy-FPS.git
cd Legaxyy-FPS

# Jalankan unit test
cargo test

# Build release super ramping (~840 KB, opt-level="z", LTO, strip)
cargo build --release
```

Output binary berada di `target\release\LegaxyyFPS.exe`.

---

## Struktur Proyek

```text
src/
├── main.rs            # Entry point, CLI flags (--open, --once), orchestrator
├── models.rs          # Telemetry payload, OsdOptions, UserSettings
├── power.rs           # Hybrid Watt aggregator & hardware TDP curve lookup
├── energy.rs          # Akumulasi kWh harian/bulanan & atomic JSON persistence
├── rtss.rs            # RTSSSharedMemoryV2 reader (FPS/1%/0.1%) & 5-style OSD writer
├── server.rs          # Embedded HTTP + WebSocket server (127.0.0.1:8766/8765)
├── tray.rs            # Native Win32 system tray menu & auto-startup task
└── sensors/
    ├── adlx.rs        # AMD ADLX GPU telemetry
    ├── nvml.rs        # NVIDIA NVML GPU telemetry
    ├── pawnio.rs      # PawnIO kernel driver CPU temp & RAPL Watt
    ├── hwinfo.rs      # HWiNFO64 shared memory reader (opsional)
    └── win32.rs       # Win32 CPU load/clock, RAM, & device detection
assets/
├── dashboard.html     # Dashboard lokal + STREAM Big-Font + 9:16 + OBS mode
├── hardware_power.json# Database kurva TDP CPU/GPU modern
├── AppIcon.ico        # Ikon aplikasi & system tray
└── pawnio/            # Modul signed PawnIO (AMDFamily17.bin, IntelMSR.bin)
```

---

<div align="center">
  <sub>Dibuat oleh <a href="https://github.com/Azizaac">Azizaac</a> · <a href="https://fps.legaxyy.my.id">fps.legaxyy.my.id</a> · Versi C# terdahulu tersedia di branch <a href="https://github.com/Azizaac/Legaxyy-FPS/tree/legacy-csharp"><code>legacy-csharp</code></a></sub>
</div>
