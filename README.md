<img src="docs/logo.svg" width="120" alt="DuckyOS logo">

# DuckyOS

**An operating system written from scratch in Rust. It has its own kernel, its own desktop, and it runs real Linux programs.**

ระบบปฏิบัติการที่เขียนเองตั้งแต่ศูนย์ด้วย Rust มีเคอร์เนลและหน้าจอของตัวเอง และเปิดโปรแกรม Linux ของจริงได้

![The DuckyOS desktop: Terminal with fastfetch](docs/images/desktop.jpg)

| Brave, unmodified, looking at this page | Settings: light or dark, two looks, your own wallpaper |
|---|---|
| ![Brave on DuckyOS](docs/images/brave.jpg) | ![Settings](docs/images/settings.jpg) |
| **Lock screen** | **Notifications of Linux programs, and their history** |
| ![Lock screen](docs/images/lock.jpg) | ![Notifications](docs/images/notifications.jpg) |

## Try it

You need Windows with [QEMU](https://www.qemu.org/) in `C:\Program Files\qemu`, and the build tools below.

```powershell
.\build.ps1
.\run.ps1
```

The first start asks for a name and a password. Then type `help` in the Terminal, press the Windows key for the apps, or try:

```text
netsurf example.com                   the built-in browser
sudo debian get brave-browser         Brave, from its own makers
sudo apt install fastfetch            any program of Debian 13
```

It also starts on a real PC from a USB stick: [docs/real-hardware.md](docs/real-hardware.md) (Thai). It is a hobby system: do not keep the only copy of anything on it.

## What is inside

Everything here was written for DuckyOS unless the table at the end says otherwise.

- **Kernel** (x86_64; about 95,000 lines of Rust in all, apps and loader included): preemptive multitasking on all CPU cores, virtual memory with copy-on-write, swap and mmap, users and file permissions, signed updates of the OS itself
- **Linux programs**: unmodified x86-64 binaries run on our own system calls. `sudo debian install` adds a real Debian with `apt`. Programs with windows (GTK, Qt, Chromium, Discord) open through our own Wayland compositor, with the sandbox of the browser intact
- **Desktop**: windows drawn by the CPU or a 3D card, wobbly if you like, Dock, Files, Text Editor, Task Manager, App Store with signed apps, notifications, music and video player, sound recorder, Thai and English
- **Disks**: ext4 with a journal (Linux can open it), encryption of the whole disk (LUKS), FAT32 and exFAT, SATA, NVMe and USB
- **Network**: own TCP/IP with IPv6, HTTPS, Wi-Fi with WPA2 (Intel 8265), Ethernet cards of Intel and Realtek
- **Devices**: USB with hubs, HD Audio with microphone, Bluetooth keyboards, mice and headphones, laptop battery and lid
- **Media**: own decoders for H.264, AAC, MP3, FLAC, JPEG, PNG and WebP
- Starts from BIOS (GRUB) and from UEFI (own loader)

Known limits: one real laptop tested so far (Dell Latitude 7480), no driver for real 3D cards (3D works through QEMU), no printing, no camera.

## Security

Programs are kept apart from each other and from the kernel, and input from disks, networks and radio is treated as hostile. Random damage is part of the tests: `tools/fattest`, `tools/ext4test`, `tools/wifitest`, `tools/dbustest` and `user/sysfuzz` throw hundreds of thousands of broken inputs at the code. Found a hole? Please open an issue, like [this very good one](https://github.com/tonnamlevelup/DuckyOS/issues/1).

## Build tools (Windows)

Rust stable with the targets `x86_64-unknown-linux-gnu` and `x86_64-unknown-uefi`, LLVM in `C:\Program Files\LLVM`, Python 3, Git for Windows (perl) and QEMU.
`build.ps1` makes `os.iso` (BIOS) and `os-uefi.img` (USB stick). How every part works, and why: [CLAUDE.md](CLAUDE.md) (Thai).

## Third-party parts

| Part | Licence |
|---|---|
| `third_party/netsurf` (NetSurf 3.11 and its libraries, nsgenbind) | NetSurf GPL v2, the rest MIT, see [its README](third_party/netsurf/README.md) |
| `third_party/quickjs` (QuickJS-ng) | MIT, see [its README](third_party/quickjs/README.md) |
| `src/intel_commands.rs`, `src/intel_gpu.rs` (register numbers, hardware workarounds, the blank 3D state and the context layout of the i915 driver of Linux) | MIT, see [the notice](third_party/i915/LICENSE) |
| `src/webp_tables.rs` (numbers of the VP8 and WebP standards, taken from the crate image 0.24.9) | MIT, text in the file |
| `user/lua` (Lua 5.4.7) | MIT |
| `src/aac_tables.rs` (numbers of the AAC standard, taken from Symphonia) | MPL 2.0, notice in the file |
| `src/h264_tables.rs` (numbers of the H.264 standard, taken from openh264, Cisco) | BSD 2-clause, notice in the file |
| `third_party/netsurf/myos/brotli.bin` (word list of RFC 7932, from Google's brotli) | MIT, notice in [its README](third_party/netsurf/README.md) |
| `store/linux-tools-*.pkg` (BusyBox 1.38.0 and musl 1.2.6, built by Alpine Linux) | GPL v2 and MIT, see [the notices](third_party/linux-tools/LICENSES.txt) |
| `src/font_thai.rs` (GNU Unifont) | GPL v2+ with font exception / OFL |
| `src/font.rs` (SeaBIOS VGA font) | public domain |
| `base.iso` (GRUB 2 boot image, used as a template) | GPL v3+, source: https://ftp.gnu.org/gnu/grub/ |
