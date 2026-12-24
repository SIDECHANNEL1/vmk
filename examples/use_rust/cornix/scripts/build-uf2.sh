#!/usr/bin/env bash
set -euo pipefail

export PATH="$HOME/.cargo/bin:$PATH"
SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CRATE_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
OUT_DIR="${1:-${CRATE_DIR}/dist}"
mkdir -p "${OUT_DIR}"
OUT_DIR="$(CDPATH='' cd -- "${OUT_DIR}" && pwd)"

if [[ -z "${CC_thumbv7em_none_eabihf:-}" ]] && ! command -v arm-none-eabi-gcc >/dev/null 2>&1; then
    ZEPHYR_GCC=""
    for cand in \
        "${ZEPHYR_SDK_INSTALL_DIR:-}/arm-zephyr-eabi/bin/arm-zephyr-eabi-gcc" \
        "${ZEPHYR_SDK_INSTALL_DIR:-}"/zephyr-sdk-*/arm-zephyr-eabi/bin/arm-zephyr-eabi-gcc \
        "$HOME/toucan2-zmk-build/sdk"/zephyr-sdk-*/arm-zephyr-eabi/bin/arm-zephyr-eabi-gcc \
        "$HOME"/zephyr-sdk-*/arm-zephyr-eabi/bin/arm-zephyr-eabi-gcc; do
        if [[ -n "${cand}" && -x "${cand}" ]]; then
            ZEPHYR_GCC="${cand}"
            break
        fi
    done
    if [[ -n "${ZEPHYR_GCC}" ]]; then
        export CC_thumbv7em_none_eabihf="${ZEPHYR_GCC}"
        export AR_thumbv7em_none_eabihf="${ZEPHYR_GCC%-gcc}-ar"
    elif [[ -x "/opt/homebrew/opt/llvm/bin/clang" ]]; then
        export CC_thumbv7em_none_eabihf="/opt/homebrew/opt/llvm/bin/clang"
        export AR_thumbv7em_none_eabihf="/opt/homebrew/opt/llvm/bin/llvm-ar"
    fi
fi

OBJCOPY="${OBJCOPY:-}"
if [[ -z "${OBJCOPY}" ]]; then
    SYSROOT="$(rustc --print sysroot)"
    HOST_TRIPLE="$(rustc -vV | awk '/^host:/{print $2}')"
    CANDIDATE="${SYSROOT}/lib/rustlib/${HOST_TRIPLE}/bin/llvm-objcopy"
    if [[ -x "${CANDIDATE}" ]]; then
        OBJCOPY="${CANDIDATE}"
    elif command -v llvm-objcopy >/dev/null 2>&1; then
        OBJCOPY="$(command -v llvm-objcopy)"
    else
        echo "error: llvm-objcopy not found (install with: rustup component add llvm-tools)" >&2
        exit 1
    fi
fi

cd "${CRATE_DIR}"
cargo build --release --bins

for bin in cornix_left cornix_right; do
    ELF="${CRATE_DIR}/target/thumbv7em-none-eabihf/release/${bin}"
    HEX="${OUT_DIR}/${bin}.hex"
    UF2="${OUT_DIR}/${bin}.uf2"
    "${OBJCOPY}" -O ihex "${ELF}" "${HEX}"
    python3 - "${HEX}" "${UF2}" <<'PY'
import hashlib
import os
import struct
import sys

UF2_MAGIC_START0 = 0x0A324655
UF2_MAGIC_START1 = 0x9E5D5157
UF2_MAGIC_END = 0x0AB16F30
UF2_FLAG_FAMILY_ID = 0x00002000
NRF52840_FAMILY_ID = 0xADA52840

hex_path, uf2_path = sys.argv[1], sys.argv[2]

mem = {}
upper = 0
with open(hex_path, "r", encoding="ascii") as f:
    for raw in f:
        line = raw.strip()
        if not line:
            continue
        assert line.startswith(":"), f"invalid ihex line: {line}"
        byte_count = int(line[1:3], 16)
        addr = int(line[3:7], 16)
        rec_type = int(line[7:9], 16)
        data = bytes.fromhex(line[9 : 9 + byte_count * 2])
        if rec_type == 0x00:
            base = upper + addr
            for i, b in enumerate(data):
                mem[base + i] = b
        elif rec_type == 0x01:
            break
        elif rec_type == 0x02:
            upper = int.from_bytes(data, "big") << 4
        elif rec_type == 0x04:
            upper = int.from_bytes(data, "big") << 16

if not mem:
    raise SystemExit("empty intel hex image")

pages = {}
for addr, b in mem.items():
    page = addr & ~0xFF
    buf = pages.setdefault(page, bytearray([0xFF] * 256))
    buf[addr - page] = b

sorted_pages = sorted(pages.items())
num_blocks = len(sorted_pages)
FLASH_ORIGIN = 0x00001000
STORAGE_START = 0x000D4000
BOOTLOADER_START = 0x000F4000
min_addr = sorted_pages[0][0]
max_end = sorted_pages[-1][0] + 256
assert min_addr >= FLASH_ORIGIN, f"UF2 starts below 0x{FLASH_ORIGIN:08x}: 0x{min_addr:08x}"
assert max_end <= STORAGE_START, f"UF2 overflows into storage (0x{STORAGE_START:08x}): 0x{max_end:08x}"
assert max_end <= BOOTLOADER_START, f"UF2 overflows into bootloader (0x{BOOTLOADER_START:08x}): 0x{max_end:08x}"

hasher = hashlib.sha256()
with open(uf2_path, "wb") as out:
    for idx, (addr, payload) in enumerate(sorted_pages):
        assert FLASH_ORIGIN <= addr and addr + 256 <= STORAGE_START, (
            f"UF2 block 0x{addr:08x} outside 0x{FLASH_ORIGIN:08x}..0x{STORAGE_START:08x}"
        )
        header = struct.pack(
            "<IIIIIIII",
            UF2_MAGIC_START0,
            UF2_MAGIC_START1,
            UF2_FLAG_FAMILY_ID,
            addr,
            256,
            idx,
            num_blocks,
            NRF52840_FAMILY_ID,
        )
        block = header + bytes(payload) + bytes(476 - 256) + struct.pack("<I", UF2_MAGIC_END)
        assert len(block) == 512
        out.write(block)
        hasher.update(block)

digest = hasher.hexdigest()
sha_path = f"{uf2_path}.sha256"
with open(sha_path, "w", encoding="ascii") as sha_out:
    sha_out.write(f"{digest}  {os.path.basename(uf2_path)}\n")

print(f"{uf2_path}: {num_blocks} blocks, range 0x{min_addr:08x}..0x{max_end:08x} ({(max_end - min_addr) / 1024:.1f} KiB)")
PY
    rm -f "${HEX}"
done

ls -lh "${OUT_DIR}/cornix_left.uf2" "${OUT_DIR}/cornix_right.uf2" \
    "${OUT_DIR}/cornix_left.uf2.sha256" "${OUT_DIR}/cornix_right.uf2.sha256"
cat "${OUT_DIR}/cornix_left.uf2.sha256" "${OUT_DIR}/cornix_right.uf2.sha256"
