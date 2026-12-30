#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
CRATE_DIR="$(cd "${SCRIPT_DIR}/.." && pwd)"
DIST_DIR="${CRATE_DIR}/dist"
DEFAULT_BACKUP_DIR="${VMK_BACKUP_DIR:-${HOME}/.local/share/vmk-cornix-backups}"

usage() {
    cat <<'EOF'
Usage:
  flash-uf2.sh --help | -h
  flash-uf2.sh --check [--mount DIR]
  flash-uf2.sh --backup-only <left|right> [--mount DIR] [--backup-dir DIR]
  flash-uf2.sh <left|right> [--mount DIR] [--backup-dir DIR] [--skip-backup]
  flash-uf2.sh --restore <BACKUP_UF2> [--mount DIR]
  flash-uf2.sh --validate <UF2>

Safely inspect, back up, flash, and restore UF2 images for the Cornix LP
split keyboard (Ebyte E73-2G4M08S1C nRF52840 with nrfmicro/Adafruit UF2 bootloader).

Modes:
  --check                  Validate local dist/cornix_{left,right}.uf2 artifacts (and
                           any sidecar .sha256 files) and inspect any mounted nRF52840
                           UF2 bootloader volume. Exits 0 even when no board is mounted;
                           exits non-zero only if local UF2 artifacts are missing or invalid.
  --backup-only SIDE       Back up CURRENT.UF2 and INFO_UF2.TXT from a validated
                           nRF52840 UF2 bootloader volume with SHA-256 verification.
  left | right             Validate dist/cornix_<side>.uf2 (including dist/cornix_<side>.uf2.sha256
                           when present), perform a mandatory verified backup of CURRENT.UF2
                           (unless --skip-backup is explicitly set), and copy the UF2 image
                           to the bootloader in a single copy without touching the volume afterward.
  --restore BACKUP_UF2     Validate a backed-up nRF52840 UF2 image (0x00001000..0x000F4000,
                           including S140+ZMK full dumps; family 0xADA52840 or the
                           bootloader's own dump family 0x239A0029) and restore it to the
                           bootloader.
  --validate FILE          Check a saved UF2 the way --restore would, without a board
                           or a mounted volume. Use it on an old backup before relying on it.

Options:
  --mount DIR              Use an explicit UF2 bootloader mount directory instead of
                           auto-scanning /Volumes/* (macOS) or /media/*/*, /run/media/*/* (Linux).
  --backup-dir DIR         Override backup root directory
                           (default: $VMK_BACKUP_DIR or ~/.local/share/vmk-cornix-backups).
  --skip-backup            Skip the mandatory CURRENT.UF2 backup before flashing.
  -h, --help               Show this help text and exit.
EOF
}

die() {
    echo "error: $*" >&2
    exit 1
}

sha256_file() {
    local path="$1"
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "${path}" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "${path}" | awk '{print $1}'
    else
        python3 - "${path}" <<'PY'
import hashlib
import sys

with open(sys.argv[1], "rb") as f:
    print(hashlib.sha256(f.read()).hexdigest())
PY
    fi
}

verify_sidecar_sha256() {
    local uf2_path="$1"
    local actual_sha="$2"
    local sidecar_path="${uf2_path}.sha256"
    if [[ -f "${sidecar_path}" ]]; then
        local expected_sha normalized_actual
        expected_sha="$(awk 'NR==1 {print $1}' "${sidecar_path}" | tr '[:upper:]' '[:lower:]')"
        normalized_actual="$(printf '%s' "${actual_sha}" | tr '[:upper:]' '[:lower:]')"
        if [[ ! "${expected_sha}" =~ ^[0-9a-f]{64}$ ]]; then
            echo "error: malformed SHA-256 sidecar ${sidecar_path}" >&2
            return 1
        fi
        if [[ "${expected_sha}" != "${normalized_actual}" ]]; then
            echo "error: SHA-256 mismatch against sidecar ${sidecar_path} (expected=${expected_sha}, actual=${normalized_actual})" >&2
            return 1
        fi
    fi
    return 0
}

# Validate a UF2 file using python3.
# Args: path mode
#   mode="firmware": magic + 256B flash payloads + family 0xADA52840 + range 0x00001000..0x000D4000
#   mode="restore":  magic + 256B flash payloads + family 0xADA52840 or the
#                    bootloader's own dump family 0x239A0029 + range 0x00001000..0x000F4000
#   mode="backup":   magic + non-zero size + valid 512-byte blocks
validate_uf2() {
    local uf2_path="$1"
    local mode="$2"
    python3 - "${uf2_path}" "${mode}" <<'PY'
import os
import struct
import sys

UF2_MAGIC_START0 = 0x0A324655
UF2_MAGIC_START1 = 0x9E5D5157
UF2_MAGIC_END = 0x0AB16F30
UF2_FLAG_NOFLASH = 0x00000001
UF2_FLAG_FAMILY_ID = 0x00002000
NRF52840_FAMILY_ID = 0xADA52840
# The nRFmicro/Adafruit UF2 bootloader stamps its own board family into the
# CURRENT.UF2 dump it exposes (0x239A0029 on the Cornix LP). A dump it wrote is
# what --restore has to put back, so restore accepts that family too.
BOOTLOADER_DUMP_FAMILY_ID = 0x239A0029
RESTORE_FAMILY_IDS = (NRF52840_FAMILY_ID, BOOTLOADER_DUMP_FAMILY_ID)

path = sys.argv[1]
mode = sys.argv[2]

if not os.path.isfile(path):
    sys.stderr.write(f"error: UF2 file not found: {path}\n")
    sys.exit(1)

size = os.path.getsize(path)
if size == 0:
    sys.stderr.write(f"error: UF2 file is empty: {path}\n")
    sys.exit(1)
if size % 512 != 0:
    sys.stderr.write(f"error: UF2 file size ({size} bytes) is not a multiple of 512: {path}\n")
    sys.exit(1)

expected_blocks = size // 512
flash_blocks = 0
min_addr = None
max_end = None
families = set()
declared_num_blocks = None
seen_blocks = set()

with open(path, "rb") as f:
    for idx in range(expected_blocks):
        block = f.read(512)
        magic0, magic1, flags, target_addr, payload_size, block_no, num_blocks, family_id = struct.unpack(
            "<IIIIIIII", block[:32]
        )
        (magic_end,) = struct.unpack("<I", block[508:512])
        if magic0 != UF2_MAGIC_START0 or magic1 != UF2_MAGIC_START1 or magic_end != UF2_MAGIC_END:
            sys.stderr.write(
                f"error: invalid UF2 magic at block {idx} in {path}: "
                f"start=0x{magic0:08x}/0x{magic1:08x}, end=0x{magic_end:08x}\n"
            )
            sys.exit(1)
        is_noflash = (flags & UF2_FLAG_NOFLASH) != 0
        if payload_size > 476 or (not is_noflash and payload_size == 0):
            sys.stderr.write(
                f"error: invalid UF2 payload size ({payload_size}) at block {idx} in {path}\n"
            )
            sys.exit(1)
        if declared_num_blocks is None:
            declared_num_blocks = num_blocks
        elif num_blocks != declared_num_blocks:
            sys.stderr.write(
                f"error: inconsistent UF2 num_blocks at block {idx} in {path}: "
                f"got {num_blocks}, expected {declared_num_blocks}\n"
            )
            sys.exit(1)
        if declared_num_blocks > 0:
            if block_no >= declared_num_blocks:
                sys.stderr.write(
                    f"error: UF2 block_no ({block_no}) out of range 0..{declared_num_blocks - 1} "
                    f"at block {idx} in {path}\n"
                )
                sys.exit(1)
            if block_no in seen_blocks:
                sys.stderr.write(
                    f"error: duplicate UF2 block_no ({block_no}) at block {idx} in {path}\n"
                )
                sys.exit(1)
            seen_blocks.add(block_no)
        if is_noflash:
            continue
        if mode in ("firmware", "restore") and payload_size != 256:
            sys.stderr.write(
                f"error: invalid UF2 flash payload size ({payload_size}, expected 256) at block {idx} in {path}\n"
            )
            sys.exit(1)
        flash_blocks += 1
        if mode == "firmware":
            if (flags & UF2_FLAG_FAMILY_ID) == 0 or family_id != NRF52840_FAMILY_ID:
                sys.stderr.write(
                    f"error: unexpected UF2 family ID at block {idx} in {path}: "
                    f"flags=0x{flags:08x}, family=0x{family_id:08x} (expected 0x{NRF52840_FAMILY_ID:08x})\n"
                )
                sys.exit(1)
        elif mode == "restore":
            if (flags & UF2_FLAG_FAMILY_ID) == 0 or family_id not in RESTORE_FAMILY_IDS:
                allowed = ", ".join(f"0x{fid:08x}" for fid in RESTORE_FAMILY_IDS)
                sys.stderr.write(
                    f"error: unexpected UF2 family ID at block {idx} in {path}: "
                    f"flags=0x{flags:08x}, family=0x{family_id:08x} (expected one of {allowed})\n"
                )
                sys.exit(1)
        if flags & UF2_FLAG_FAMILY_ID:
            families.add(family_id)
        end_addr = target_addr + payload_size
        if min_addr is None or target_addr < min_addr:
            min_addr = target_addr
        if max_end is None or end_addr > max_end:
            max_end = end_addr

if declared_num_blocks is not None and declared_num_blocks > 0 and (
    declared_num_blocks != expected_blocks or len(seen_blocks) != declared_num_blocks
):
    sys.stderr.write(
        f"error: incomplete UF2 block coverage in {path}: "
        f"found {len(seen_blocks)} unique block(s) across {expected_blocks} block(s), "
        f"declared {declared_num_blocks}\n"
    )
    sys.exit(1)

if mode in ("firmware", "restore") and flash_blocks == 0:
    sys.stderr.write(f"error: UF2 file contains no flashable blocks: {path}\n")
    sys.exit(1)

if mode == "firmware":
    lower, upper = 0x00001000, 0x000D4000
    if min_addr < lower or max_end > upper:
        sys.stderr.write(
            f"error: UF2 flash range 0x{min_addr:08x}..0x{max_end:08x} outside firmware bounds "
            f"0x{lower:08x}..0x{upper:08x} ({path})\n"
        )
        sys.exit(1)
elif mode == "restore":
    lower, upper = 0x00001000, 0x000F4000
    if min_addr < lower or max_end > upper:
        sys.stderr.write(
            f"error: UF2 flash range 0x{min_addr:08x}..0x{max_end:08x} outside restore bounds "
            f"0x{lower:08x}..0x{upper:08x} ({path})\n"
        )
        sys.exit(1)

fam_desc = ",".join(f"0x{fid:08X}" for fid in sorted(families)) if families else "none"
range_desc = f"0x{min_addr:08x}..0x{max_end:08x}" if min_addr is not None else "none"
print(
    f"{expected_blocks} blocks, {size} bytes, family {fam_desc}, "
    f"range {range_desc}"
)
PY
}

is_nrf52840_bootloader_dir() {
    local dir="$1"
    local info_file="${dir}/INFO_UF2.TXT"
    [[ -d "${dir}" && -f "${info_file}" ]] || return 1
    grep -qiE 'nRF52840|nrfmicro|Adafruit|Cornix' "${info_file}"
}

discover_bootloader_mounts() {
    local -a candidates=()
    local os_name
    os_name="$(uname -s)"

    if [[ "${os_name}" == "Darwin" ]]; then
        local d
        for d in /Volumes/*; do
            [[ -d "${d}" ]] || continue
            if is_nrf52840_bootloader_dir "${d}"; then
                candidates+=("${d}")
            fi
        done
    else
        local d
        for d in /media/*/* /run/media/*/*; do
            [[ -d "${d}" ]] || continue
            if is_nrf52840_bootloader_dir "${d}"; then
                candidates+=("${d}")
            fi
        done
    fi

    if (( ${#candidates[@]} > 0 )); then
        printf '%s\n' "${candidates[@]}"
    fi
}

resolve_single_mount() {
    local explicit_mount="$1"

    if [[ -n "${explicit_mount}" ]]; then
        [[ -d "${explicit_mount}" ]] || die "mount directory does not exist: ${explicit_mount}"
        [[ -f "${explicit_mount}/INFO_UF2.TXT" ]] || die "INFO_UF2.TXT not found in ${explicit_mount}"
        is_nrf52840_bootloader_dir "${explicit_mount}" || die "INFO_UF2.TXT in ${explicit_mount} does not match an nRF52840 (nrfmicro/Adafruit/Cornix) UF2 bootloader"
        printf '%s\n' "${explicit_mount}"
        return 0
    fi

    local -a found=()
    local line
    while IFS= read -r line; do
        [[ -n "${line}" ]] && found+=("${line}")
    done < <(discover_bootloader_mounts)

    if (( ${#found[@]} == 0 )); then
        die "no nRF52840 (nrfmicro/Adafruit/Cornix) UF2 bootloader volume found (double-tap reset or pass --mount DIR)"
    elif (( ${#found[@]} > 1 )); then
        echo "error: multiple nRF52840 UF2 bootloader volumes detected:" >&2
        printf '  - %s\n' "${found[@]}" >&2
        die "disconnect extra boards or pass --mount DIR to select one explicitly"
    fi

    printf '%s\n' "${found[0]}"
}

copy_uf2_to_mount() {
    local src_uf2="$1"
    local mount_dir="$2"
    local dest_name
    dest_name="$(basename "${src_uf2}")"
    # Avoid colliding with GhostFAT's read-only virtual CURRENT.UF2 entry on the bootloader volume.
    case "$(printf '%s' "${dest_name}" | tr '[:lower:]' '[:upper:]')" in
        CURRENT.UF2)
            dest_name="RESTORE.UF2"
            ;;
    esac
    local dest_path="${mount_dir}/${dest_name}"

    echo "Copying $(basename "${src_uf2}") -> ${dest_path} ..."
    if [[ "$(uname -s)" == "Darwin" ]]; then
        cp -X "${src_uf2}" "${dest_path}"
    else
        cp "${src_uf2}" "${dest_path}"
    fi
    echo "Transfer complete."
}

perform_backup() {
    local side="$1"
    local mount_dir="$2"
    local backup_root="$3"
    local validate_mode="${4:-backup}"

    local src_uf2="${mount_dir}/CURRENT.UF2"
    local src_info="${mount_dir}/INFO_UF2.TXT"

    [[ -f "${src_info}" ]] || die "INFO_UF2.TXT missing at ${mount_dir}"
    [[ -f "${src_uf2}" ]] || die "CURRENT.UF2 missing at ${mount_dir}; refusing to proceed without a valid backup"

    mkdir -p "${backup_root}"

    local stamp base_dir dest_dir suffix
    stamp="$(date -u +%Y%m%dT%H%M%SZ)"
    base_dir="${backup_root}/${stamp}-${side}"
    dest_dir="${base_dir}"
    suffix=1
    while ! mkdir "${dest_dir}" 2>/dev/null; do
        [[ -e "${dest_dir}" || -L "${dest_dir}" ]] || die "failed to create backup directory: ${dest_dir}"
        dest_dir="${base_dir}-${suffix}"
        suffix=$((suffix + 1))
    done

    local dst_uf2="${dest_dir}/CURRENT.UF2"
    local dst_info="${dest_dir}/INFO_UF2.TXT"

    echo "Backing up ${mount_dir} -> ${dest_dir} ..."
    cp "${src_info}" "${dst_info}"
    cp "${src_uf2}" "${dst_uf2}"

    local uf2_meta
    uf2_meta="$(validate_uf2 "${dst_uf2}" "${validate_mode}")"

    local src_sha dst_sha info_sha
    src_sha="$(sha256_file "${src_uf2}")"
    dst_sha="$(sha256_file "${dst_uf2}")"
    info_sha="$(sha256_file "${dst_info}")"

    if [[ "${src_sha}" != "${dst_sha}" ]]; then
        die "backup SHA-256 mismatch for CURRENT.UF2 (source=${src_sha}, backup=${dst_sha})"
    fi

    {
        printf '%s  CURRENT.UF2\n' "${dst_sha}"
        printf '%s  INFO_UF2.TXT\n' "${info_sha}"
    } > "${dest_dir}/SHA256SUMS.txt"

    # A backup that --restore would reject is worth saying now, not when it is needed.
    if [[ "${validate_mode}" == "backup" ]] && ! validate_uf2 "${dst_uf2}" restore >/dev/null 2>&1; then
        echo "warning: this backup would not pass --restore validation; keep it, but capture a fresh dump before relying on it" >&2
    fi

    echo "Backup verified: ${dest_dir}"
    echo "  CURRENT.UF2: ${uf2_meta}"
    echo "  SHA-256:     ${dst_sha}"
}

run_check() {
    local explicit_mount="$1"

    echo "== Bootloader Check =="
    if [[ -n "${explicit_mount}" ]]; then
        if is_nrf52840_bootloader_dir "${explicit_mount}"; then
            echo "Bootloader volume: ${explicit_mount}"
            echo "INFO_UF2.TXT:"
            sed 's/^/  /' "${explicit_mount}/INFO_UF2.TXT"
            if [[ -f "${explicit_mount}/CURRENT.UF2" ]]; then
                local cur_size
                cur_size="$(wc -c < "${explicit_mount}/CURRENT.UF2" | tr -d '[:space:]')"
                echo "CURRENT.UF2: ${cur_size} bytes"
            else
                echo "CURRENT.UF2: not present"
            fi
        else
            echo "Bootloader volume: not mounted (${explicit_mount} does not contain a valid nRF52840/Cornix INFO_UF2.TXT)"
        fi
    else
        local -a found=()
        local line
        while IFS= read -r line; do
            [[ -n "${line}" ]] && found+=("${line}")
        done < <(discover_bootloader_mounts)

        if (( ${#found[@]} == 0 )); then
            echo "Bootloader volume: not mounted"
        else
            local vol
            for vol in "${found[@]}"; do
                echo "Bootloader volume: ${vol}"
                echo "INFO_UF2.TXT:"
                sed 's/^/  /' "${vol}/INFO_UF2.TXT"
                if [[ -f "${vol}/CURRENT.UF2" ]]; then
                    local cur_size
                    cur_size="$(wc -c < "${vol}/CURRENT.UF2" | tr -d '[:space:]')"
                    echo "CURRENT.UF2: ${cur_size} bytes"
                else
                    echo "CURRENT.UF2: not present"
                fi
            done
        fi
    fi

    echo ""
    echo "== Local UF2 Artifacts =="
    local status=0
    local side
    for side in left right; do
        local uf2_path="${DIST_DIR}/cornix_${side}.uf2"
        if meta="$(validate_uf2 "${uf2_path}" firmware)"; then
            local digest
            digest="$(sha256_file "${uf2_path}")"
            if verify_sidecar_sha256 "${uf2_path}" "${digest}"; then
                echo "cornix_${side}.uf2: OK (${meta})"
                echo "  SHA-256: ${digest}"
                if [[ -f "${uf2_path}.sha256" ]]; then
                    echo "  Sidecar: ${uf2_path}.sha256 (verified)"
                fi
            else
                echo "cornix_${side}.uf2: SIDECAR MISMATCH (${uf2_path}.sha256)" >&2
                status=1
            fi
        else
            echo "cornix_${side}.uf2: INVALID or MISSING (${uf2_path})" >&2
            status=1
        fi
    done

    return "${status}"
}

main() {
    local mode=""
    local side=""
    local restore_path=""
    local explicit_mount=""
    local backup_dir="${DEFAULT_BACKUP_DIR}"
    local skip_backup=0

    if (( $# == 0 )); then
        usage
        exit 1
    fi

    while (( $# > 0 )); do
        case "$1" in
            -h|--help)
                usage
                exit 0
                ;;
            --check)
                [[ -z "${mode}" ]] || die "conflicting mode: --check cannot be combined with ${mode}"
                mode="check"
                shift
                ;;
            --backup-only)
                [[ -z "${mode}" ]] || die "conflicting mode: --backup-only cannot be combined with ${mode}"
                (( $# >= 2 )) || die "--backup-only requires SIDE (left or right)"
                mode="backup-only"
                side="$2"
                [[ "${side}" == "left" || "${side}" == "right" ]] || die "invalid side for --backup-only: ${side} (expected left or right)"
                shift 2
                ;;
            --restore)
                [[ -z "${mode}" ]] || die "conflicting mode: --restore cannot be combined with ${mode}"
                (( $# >= 2 )) || die "--restore requires BACKUP_UF2 path"
                mode="restore"
                restore_path="$2"
                shift 2
                ;;
            --validate)
                [[ -z "${mode}" ]] || die "conflicting mode: --validate cannot be combined with ${mode}"
                (( $# >= 2 )) || die "--validate requires a UF2 path"
                mode="validate"
                restore_path="$2"
                shift 2
                ;;
            --mount)
                (( $# >= 2 )) || die "--mount requires a directory path"
                explicit_mount="$2"
                shift 2
                ;;
            --backup-dir)
                (( $# >= 2 )) || die "--backup-dir requires a directory path"
                backup_dir="$2"
                shift 2
                ;;
            --skip-backup)
                skip_backup=1
                shift
                ;;
            left|right)
                [[ -z "${mode}" ]] || die "unexpected positional argument '$1' with mode '${mode}'"
                mode="flash"
                side="$1"
                shift
                ;;
            *)
                die "unknown argument: $1 (run with --help for usage)"
                ;;
        esac
    done

    [[ -n "${mode}" ]] || die "no action specified (run with --help for usage)"

    case "${mode}" in
        check)
            run_check "${explicit_mount}"
            ;;
        backup-only)
            local mount_dir
            mount_dir="$(resolve_single_mount "${explicit_mount}")"
            perform_backup "${side}" "${mount_dir}" "${backup_dir}"
            ;;
        flash)
            local uf2_path="${DIST_DIR}/cornix_${side}.uf2"
            echo "Validating local firmware: ${uf2_path}"
            local fw_meta fw_sha
            fw_meta="$(validate_uf2 "${uf2_path}" firmware)"
            fw_sha="$(sha256_file "${uf2_path}")"
            verify_sidecar_sha256 "${uf2_path}" "${fw_sha}" || exit 1
            echo "  OK: ${fw_meta}"
            echo "  SHA-256: ${fw_sha}"
            if [[ -f "${uf2_path}.sha256" ]]; then
                echo "  Sidecar: ${uf2_path}.sha256 (verified)"
            fi

            local mount_dir
            mount_dir="$(resolve_single_mount "${explicit_mount}")"
            echo "Validated bootloader mount: ${mount_dir}"

            if (( skip_backup == 0 )); then
                perform_backup "${side}" "${mount_dir}" "${backup_dir}" restore
            else
                echo "WARNING: --skip-backup set; skipping CURRENT.UF2 backup."
            fi

            copy_uf2_to_mount "${uf2_path}" "${mount_dir}"
            ;;
        validate)
            echo "Validating saved UF2: ${restore_path}"
            local v_meta v_sha
            v_meta="$(validate_uf2 "${restore_path}" restore)"
            v_sha="$(sha256_file "${restore_path}")"
            echo "  OK: ${v_meta}"
            echo "  SHA-256: ${v_sha}"
            echo "  This image would be accepted by --restore."
            ;;
        restore)
            echo "Validating restore image: ${restore_path}"
            local rest_meta rest_sha
            rest_meta="$(validate_uf2 "${restore_path}" restore)"
            rest_sha="$(sha256_file "${restore_path}")"
            echo "  OK: ${rest_meta}"
            echo "  SHA-256: ${rest_sha}"

            local mount_dir
            mount_dir="$(resolve_single_mount "${explicit_mount}")"
            echo "Validated bootloader mount: ${mount_dir}"

            copy_uf2_to_mount "${restore_path}" "${mount_dir}"
            ;;
    esac
}

main "$@"
