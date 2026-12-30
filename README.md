# LegaxyyFPS (Rust Rewrite)

Rewrite ringan dari `Azizaac/Legaxyy-FPS` ke Rust native Windows tanpa `.NET runtime` dan tanpa `WebView2`/Chromium.

## Ukuran & Resource (Terukur di Windows 11, Ryzen 5 7500F + RX 9070 XT)
- **Single binary**: `target/release/LegaxyyFPS.exe` (~748 KB, sudah include dashboard HTML, icon tray, & `hardware_power.json`).
- **RAM**: ~7.8 MB Private (~21 MB Working Set termasuk DLL driver GPU).
- **Zero WebView2**: Dashboard tetap 100% jalan di browser (`http://127.0.0.1:8766`) atau OBS Browser Source.

## Fitur
- **Sensor Hardware Native**:
  - **AMD GPU (ADLX `amdadlx64.dll`)**: Temp, Hotspot, Total Board Power (Watt riil), Load, Core/VRAM Clock, Fan RPM, VRAM Used/Total.
  - **NVIDIA GPU (NVML `nvml.dll`)**: Temp, Power (Watt riil), Load, Core/Mem Clock, VRAM Used/Total.
  - **HWiNFO64 Shared Memory (`Global\HWiNFO_SENS_SM2`)**: otomatis terdeteksi jika HWiNFO64 aktif (menambahkan CPU Temp, CPU Package Watt riil, PSU Watt riil, GPU Memory Temp).
  - **Win32 Native**: CPU load (`GetSystemTimes`), CPU clock (`CallNtPowerInformation`), physical RAM (`GlobalMemoryStatusEx`), deteksi Desktop/Laptop.
- **Watt & PLN Tracker**:
  - Estimasi daya hybrid (menggunakan Watt GPU/CPU/PSU riil bila tersedia + kurva TDP non-linear dari `hardware_power.json` yang sudah diperbarui hingga RX 9070 XT, Ryzen 7000/9000, RTX 50-series).
  - Akumulasi kWh & biaya Rp PLN harian + siklus tagihan bulanan, tersimpan otomatis (atomic write) di `%LocalAppData%\LegaxyyFPS\energy_log.json` (kompatibel dengan data LegaxyyFPS C# sebelumnya).
- **RTSS In-Game FPS & OSD**:
  - Membaca FPS, frametime, 1% low, 0.1% low dari `RTSSSharedMemoryV2`.
  - Menulis OSD ke RTSS dengan 4 gaya (`FullAllInOne`, `HorizontalBar`, `StackedBlock`, `Minimal`) dan bersih otomatis saat keluar.
- **System Tray Native Win32**:
  - Klik kanan tray untuk buka dashboard, toggle RTSS OSD, ganti gaya OSD, toggle auto-startup, dan keluar.

## Cara Pakai & Build
```powershell
# Build release (~750 KB)
cargo build --release

# Jalankan di system tray
.\target\release\LegaxyyFPS.exe

# Jalankan + langsung buka dashboard di browser
.\target\release\LegaxyyFPS.exe --open

# Cek snapshot sensor sekali di terminal (debug/diagnostik)
.\target\release\LegaxyyFPS.exe --once
```
