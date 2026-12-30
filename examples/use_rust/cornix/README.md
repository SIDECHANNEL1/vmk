# VMK Cornix LP Firmware (Pure Rust / RMK + Rynk)

Pure-Rust split BLE/USB firmware for the **Cornix LP** keyboard (two Ebyte E73-2G4M08S1C nRF52840 halves, 48 Kailh Choc V2 keys + 2 EC11 rotary encoders whose push switches are matrix keys = 50 matrix positions), configured with the **Rynk** live keymap and layout protocol for VMK Studio.

> **Hardware verification status:** Not yet verified on physical Cornix LP hardware. Build artifacts and UF2 flash bounds are validated offline; verify `CURRENT.UF2` backup before flashing a physical board.

## Hardware Mapping

- **Left half (`cornix_left`, central):**
  - Matrix (`col2row`, 4x7, global cols `0..=6`):
    - Row inputs (active-high, pull-down): `P0.30, P0.31, P0.29, P0.02`
    - Column outputs (active-high): `P0.28, P0.03, P1.10, P1.11, P1.13, P0.09, P0.10`
    - Encoder push switch: matrix coordinate `(2, 6)` (`CapsLock` on layer 0)
  - Rotary encoder (`id = 0`, EC11): `A = P1.04`, `B = P1.06` (internal pull-up, resolution `4` steps per detent; default `AudioVolUp` / `AudioVolDown`)
  - Battery sense: `P0.05` (`SAADC` `AIN3`, `2.0 MΩ` measured / `2.806 MΩ` total voltage divider = `2.0 MΩ + 806 kΩ`; no divider-enable pin and no charger-status pin)
  - Host protocol & runtime: USB HID + BLE HID (5 profiles, `user!(0..=4)` + `BT_CLR`) + **Rynk** (`GetLayout` baked from `keyboard.toml`, hardware unlock chord `(0,0) + (0,5)`) + `WpmProcessor` + hardware watchdog (`Nrf52Watchdog`)
  - Storage & power: 32-sector Flash storage at `0xD4000..0xF4000` (128 KiB) and 60-minute System-ON idle sleep (`split_central_sleep_timeout_seconds = 3600`)
- **Right half (`cornix_right`, peripheral):**
  - Matrix (`col2row`, 4x7, `col_offset = 7` -> global cols `7..=13`, physical left-to-right columns mapped to `12..=7`):
    - Row inputs (active-high, pull-down): `P1.09, P0.28, P0.03, P1.10`
    - Column outputs (active-high): `P0.30, P0.31, P0.29, P0.02, P1.13, P0.10, P0.09`
    - Encoder push switch: matrix coordinate `(1, 13)` (`AudioMute` on layer 0)
  - Rotary encoder (`id = 1`, EC11): `A = P1.04`, `B = P1.06` (internal pull-up, resolution `4` steps per detent; default `PageUp` / `PageDown`)
  - Battery sense: `P0.05` (`SAADC` `AIN3`, `2.0 MΩ` / `2.806 MΩ` divider; no enable or charger-status pin)
  - Storage & runtime: 32-sector Flash storage at `0xD4000..0xF4000` (128 KiB) + BLE split peripheral link + hardware watchdog (`Nrf52Watchdog`)
- **Unpopulated / unused peripherals:** No display, no trackpad, and WS2812 RGB underglow is left unimplemented (disabled in stock board definition).

## Flash & Bootloader Compatibility Warning (E73-2G4M08S1C / nrfmicro UF2)

- Partition layout on each nRF52840 half:
  - `0x00000000..0x00001000` (4 KiB): MBR / `sd_partition`
  - `0x00001000..0x000D4000` (844 KiB; `memory.x` links `FLASH` at `0x00001000` with conservative `LENGTH = 0xC3000`): application firmware
  - `0x000D4000..0x000F4000` (128 KiB, 32 x 4 KiB sectors): `StorageConfig` persistent storage
  - `0x000F4000..0x00100000` (48 KiB): nrfmicro / Adafruit nRF52 UF2 `boot_partition`
- **SoftDevice region reclaim (`0x00001000..0x00027000`):** RMK (`nrf-sdc`) links directly at `0x00001000`. Flashing a `0x00001000`-based UF2 overwrites any pre-flashed Nordic S140 SoftDevice image in `0x00001000..0x00027000`.
- **Backing up and restoring `CURRENT.UF2`:** Always keep the verified `CURRENT.UF2` backup captured before the first flash. To return to a SoftDevice-dependent firmware later, run `bash examples/use_rust/cornix/scripts/flash-uf2.sh --restore BACKUP_DIR/CURRENT.UF2` from the repository root (which writes the file as `RESTORE.UF2` on the UF2 volume so it does not collide with GhostFAT's read-only virtual `CURRENT.UF2` entry).

## Build UF2 Images

From the repository root (or `./scripts/build-uf2.sh` inside `examples/use_rust/cornix/`):

```bash
bash examples/use_rust/cornix/scripts/build-uf2.sh
```

Outputs in `examples/use_rust/cornix/dist/`:
- `cornix_left.uf2` and `cornix_left.uf2.sha256`
- `cornix_right.uf2` and `cornix_right.uf2.sha256`

All generated UF2 blocks use nRF52840 family ID `0xADA52840` and are verified to stay within `0x00001000..0x000D4000` (strictly below `0x000D4000` storage and `0x000F4000` bootloader).

## Safe Flashing & Rollback

Use `scripts/flash-uf2.sh` to validate local UF2 and `.sha256` sidecar artifacts, capture a SHA-256-verified `CURRENT.UF2` backup before writing, and perform a single clean copy to the bootloader volume:

```bash
cd examples/use_rust/cornix

# Check mounted nRF52840 UF2 bootloader volume and verify dist/ UF2 + .sha256 artifacts
./scripts/flash-uf2.sh --check

# Flash left (central) or right (peripheral) half (automatically backs up CURRENT.UF2 first)
./scripts/flash-uf2.sh left
./scripts/flash-uf2.sh right

# Optional: back up CURRENT.UF2 without flashing
./scripts/flash-uf2.sh --backup-only left

# Roll back to a saved backup (supports full dumps in 0x00001000..0x000F4000, copied as RESTORE.UF2)
./scripts/flash-uf2.sh --restore BACKUP_DIR/CURRENT.UF2

# Check a saved UF2 exactly as --restore would, without a board or a mounted volume
./scripts/flash-uf2.sh --validate BACKUP_DIR/CURRENT.UF2

# Offline regression tests for the helper (no board, no mount, no network)
bash examples/use_rust/cornix/scripts/test-flash-uf2.sh
```

The backup taken before a flash must pass the same validation `--restore` uses; if the dump would be rejected, the helper refuses to flash and `--backup-only` warns instead.

Backups are saved under `${VMK_BACKUP_DIR:-~/.local/share/vmk-cornix-backups}/YYYYMMDDTHHMMSSZ-<side>/` with `CURRENT.UF2`, `INFO_UF2.TXT`, and `SHA256SUMS.txt`. On macOS, `flash-uf2.sh` copies with `cp -X` and performs no post-copy `sync`, `ls`, or `diskutil` access against the mounted volume.
