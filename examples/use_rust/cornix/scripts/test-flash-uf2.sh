#!/usr/bin/env bash
# Offline regression tests for the Cornix LP flash-uf2.sh helper.
#
# Every case builds its own UF2 fixtures and a fake bootloader volume in a
# temporary directory, so the suite needs no board, no mounted volume and no
# network. The helper is copied into the temporary tree first, because it
# derives its dist/ directory from its own location.
#
# Usage: bash examples/use_rust/cornix/scripts/test-flash-uf2.sh
set -uo pipefail

HERE="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
WORK="$(mktemp -d "${TMPDIR:-/tmp}/flash-uf2-cornix-test.XXXXXX")"
trap 'rm -rf "${WORK}"' EXIT

CRATE="${WORK}/crate"
mkdir -p "${CRATE}/scripts" "${CRATE}/dist"
cp "${HERE}/flash-uf2.sh" "${CRATE}/scripts/flash-uf2.sh"
chmod +x "${CRATE}/scripts/flash-uf2.sh"
SCRIPT="${CRATE}/scripts/flash-uf2.sh"
DIST="${CRATE}/dist"

FAMILY_NRF52840=0xADA52840
# Seeed's USB VID/PID for the XIAO nRF52840 DFU screen. It is not a UF2 family
# ID, and the Cornix helper does not accept it on either path.
SEEED_USB_ID=0x28860044
FAMILY_UNKNOWN=0x1E1F2D3C
# The nRFmicro/Adafruit bootloader stamps its own board family into the
# CURRENT.UF2 dump it exposes on the Cornix LP. --restore must accept it;
# firmware validation must not.
BOOTLOADER_DUMP_FAMILY=0x239A0029

PASS=0
FAIL=0
FAILED=()

ok()   { PASS=$((PASS + 1)); printf '  ok    %s\n' "$1"; }
bad()  { FAIL=$((FAIL + 1)); FAILED+=("$1"); printf '  FAIL  %s\n' "$1"; }

# sha256_of <file>: portable on macOS (shasum) and Linux (sha256sum).
sha256_of() {
    if command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$1" | awk '{print $1}'
    elif command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$1" | awk '{print $1}'
    else
        python3 - "$1" <<'PY'
import hashlib
import sys

with open(sys.argv[1], "rb") as handle:
    print(hashlib.sha256(handle.read()).hexdigest())
PY
    fi
}

# verify_manifest <backup-dir>: every entry in SHA256SUMS.txt must match.
verify_manifest() {
    local dir="$1" expected name
    [[ -f "${dir}/SHA256SUMS.txt" ]] || return 1
    while read -r expected name; do
        [[ -n "${expected}" && -n "${name}" ]] || continue
        [[ -f "${dir}/${name}" ]] || return 1
        [[ "$(sha256_of "${dir}/${name}")" == "${expected}" ]] || return 1
    done <"${dir}/SHA256SUMS.txt"
    return 0
}

# run <name> <ok|fail> <command...>
run() {
    local name="$1" expect="$2"
    shift 2
    local status=0
    "$@" >"${WORK}/last.log" 2>&1 || status=$?
    if [[ "${expect}" == ok && ${status} -eq 0 ]]; then
        ok "${name}"
    elif [[ "${expect}" == fail && ${status} -ne 0 ]]; then
        ok "${name}"
    else
        bad "${name} (exit ${status}, expected ${expect})"
        tail -n 6 "${WORK}/last.log" | sed 's/^/          /'
    fi
}

# uf2gen <out> [--blocks N] [--declared N] [--payload N] [--family HEX]
#             [--addr HEX] [--stride N] [--drop K] [--dup K] [--noflash]
#             [--truncate BYTES] [--mismatch K:M]
uf2gen() {
    python3 - "$@" <<'PY'
import struct
import sys

MAGIC0, MAGIC1, MAGIC_END = 0x0A324655, 0x9E5D5157, 0x0AB16F30
FLAG_NOFLASH, FLAG_FAMILY = 0x00000001, 0x00002000

opts = {
    "out": sys.argv[1],
    "blocks": 16,
    "declared": None,
    "payload": 256,
    "family": 0xADA52840,
    "addr": 0x1000,
    "stride": 256,
    "drop": None,
    "dup": None,
    "noflash": False,
    "truncate": None,
    "mismatch": None,
}

i = 2
while i < len(sys.argv):
    key = sys.argv[i].lstrip("-")
    if key == "noflash":
        opts[key] = True
        i += 1
        continue
    value = sys.argv[i + 1]
    i += 2
    if key == "mismatch":
        block, declared = value.split(":")
        opts[key] = (int(block, 0), int(declared, 0))
    elif key == "family":
        opts[key] = int(value, 0)
    elif key in ("blocks", "declared", "payload", "addr", "stride", "drop", "dup", "truncate"):
        opts[key] = int(value, 0)

declared = opts["declared"] if opts["declared"] is not None else opts["blocks"]
blocks = []
for index in range(opts["blocks"]):
    address = opts["addr"] + index * opts["stride"]
    flags = FLAG_FAMILY | (FLAG_NOFLASH if opts["noflash"] else 0)
    num_blocks = declared
    if opts["mismatch"] is not None and opts["mismatch"][0] == index:
        num_blocks = opts["mismatch"][1]
    header = struct.pack(
        "<IIIIIIII", MAGIC0, MAGIC1, flags, address, opts["payload"], index, num_blocks, opts["family"]
    )
    payload = b"\xaa" * opts["payload"]
    block = header + payload + b"\x00" * (476 - len(payload)) + struct.pack("<I", MAGIC_END)
    assert len(block) == 512, len(block)
    blocks.append(block)

if opts["drop"] is not None:
    blocks.pop(opts["drop"])
if opts["dup"] is not None:
    blocks.insert(opts["dup"], blocks[opts["dup"]])

data = b"".join(blocks)
if opts["truncate"] is not None:
    data = data[: opts["truncate"]]
with open(opts["out"], "wb") as handle:
    handle.write(data)
PY
}

make_mount() { # make_mount <dir> <current.uf2>
    mkdir -p "$1"
    printf 'UF2 Bootloader v3.13.0 SFHWRO\nModel: nRF52840 nrfmicro\nBoard-ID: nRF52840-nrfmicro-v1.0\n' >"$1/INFO_UF2.TXT"
    cp "$2" "$1/CURRENT.UF2"
}

set_dist() { # set_dist <left|right> <file>
    cp "$2" "${DIST}/cornix_$1.uf2"
}

# A fixed clock, so two backup runs land on the same timestamp.
FAKEBIN="${WORK}/bin"
mkdir -p "${FAKEBIN}"
cat >"${FAKEBIN}/date" <<'FAKEDATE'
#!/usr/bin/env bash
if [[ "${1:-}" == "-u" ]]; then
    shift
fi
if [[ "${1:-}" == "+%Y%m%dT%H%M%SZ" ]]; then
    printf '20260101T000000Z\n'
    exit 0
fi
exec /bin/date "$@"
FAKEDATE
chmod +x "${FAKEBIN}/date"

echo "== UF2 validation (--check, local artifacts)"

uf2gen "${DIST}/cornix_left.uf2"
uf2gen "${DIST}/cornix_right.uf2"
run "complete firmware passes (positive control)" ok "$SCRIPT" --check

uf2gen "${WORK}/missing-block.uf2" --drop 5
set_dist left "${WORK}/missing-block.uf2"
run "rejects firmware missing a whole block" fail "$SCRIPT" --check

uf2gen "${WORK}/repeated-block.uf2" --dup 5
set_dist left "${WORK}/repeated-block.uf2"
run "rejects a repeated block number" fail "$SCRIPT" --check

uf2gen "${WORK}/inconsistent.uf2" --mismatch 7:99
set_dist left "${WORK}/inconsistent.uf2"
run "rejects inconsistent num_blocks across blocks" fail "$SCRIPT" --check

uf2gen "${WORK}/short-set.uf2" --blocks 12 --declared 16
set_dist left "${WORK}/short-set.uf2"
run "rejects a block set shorter than declared" fail "$SCRIPT" --check

uf2gen "${WORK}/truncated.uf2" --truncate 5000
set_dist left "${WORK}/truncated.uf2"
run "rejects a file truncated inside a block" fail "$SCRIPT" --check

uf2gen "${WORK}/short-payload.uf2" --payload 128
set_dist left "${WORK}/short-payload.uf2"
run "rejects a short flash payload" fail "$SCRIPT" --check

uf2gen "${WORK}/noflash-only.uf2" --noflash
set_dist left "${WORK}/noflash-only.uf2"
run "rejects an image with only non-flash blocks" fail "$SCRIPT" --check

uf2gen "${WORK}/out-of-bounds.uf2" --addr 0xD4000 --blocks 2
set_dist left "${WORK}/out-of-bounds.uf2"
run "rejects firmware starting at the storage region" fail "$SCRIPT" --check

uf2gen "${WORK}/crosses-storage.uf2" --addr 0xD3F00 --blocks 2
set_dist left "${WORK}/crosses-storage.uf2"
run "rejects firmware that crosses into the storage region" fail "$SCRIPT" --check

uf2gen "${WORK}/wrong-family.uf2" --family "${SEEED_USB_ID}"
set_dist left "${WORK}/wrong-family.uf2"
run "rejects a non-nRF52840 firmware family" fail "$SCRIPT" --check

uf2gen "${WORK}/firmware-bootloader-dump-family.uf2" --family "${BOOTLOADER_DUMP_FAMILY}"
set_dist left "${WORK}/firmware-bootloader-dump-family.uf2"
run "rejects the bootloader dump family as firmware" fail "$SCRIPT" --check

uf2gen "${DIST}/cornix_left.uf2"
rm -f "${DIST}/cornix_right.uf2"
run "reports a missing local artifact" fail "$SCRIPT" --check
uf2gen "${DIST}/cornix_right.uf2"

echo "== SHA-256 sidecars"

sidecar_sha="$(sha256_of "${DIST}/cornix_left.uf2")"
printf '%s  cornix_left.uf2\n' "${sidecar_sha}" >"${DIST}/cornix_left.uf2.sha256"
run "accepts a matching sidecar" ok "$SCRIPT" --check

printf '%s  cornix_left.uf2\n' "0000000000000000000000000000000000000000000000000000000000000000" \
    >"${DIST}/cornix_left.uf2.sha256"
run "rejects a sidecar that does not match the artifact" fail "$SCRIPT" --check

printf 'not-a-digest\n' >"${DIST}/cornix_left.uf2.sha256"
run "rejects a malformed sidecar" fail "$SCRIPT" --check
rm -f "${DIST}/cornix_left.uf2.sha256"

echo "== Restore validation"

MNT="${WORK}/mount"
uf2gen "${WORK}/restore-ok.uf2" --blocks 40
make_mount "${MNT}" "${WORK}/restore-ok.uf2"
run "restores a complete nRF52840 dump" ok "$SCRIPT" --restore "${WORK}/restore-ok.uf2" --mount "${MNT}"

uf2gen "${WORK}/restore-bootloader-dump-family.uf2" --blocks 40 --family "${BOOTLOADER_DUMP_FAMILY}"
run "accepts the bootloader's own dump family on restore" ok \
    "$SCRIPT" --restore "${WORK}/restore-bootloader-dump-family.uf2" --mount "${MNT}"

uf2gen "${WORK}/restore-seeed-usb-id.uf2" --blocks 40 --family "${SEEED_USB_ID}"
run "rejects a Seeed USB ID in the UF2 family field" fail \
    "$SCRIPT" --restore "${WORK}/restore-seeed-usb-id.uf2" --mount "${MNT}"

uf2gen "${WORK}/restore-unknown-family.uf2" --blocks 40 --family "${FAMILY_UNKNOWN}"
run "rejects an undocumented UF2 family" fail \
    "$SCRIPT" --restore "${WORK}/restore-unknown-family.uf2" --mount "${MNT}"

uf2gen "${WORK}/restore-past-bounds.uf2" --addr 0xF4000 --blocks 2
run "rejects a restore image past the restore bounds" fail \
    "$SCRIPT" --restore "${WORK}/restore-past-bounds.uf2" --mount "${MNT}"

uf2gen "${WORK}/restore-below-bounds.uf2" --addr 0x0 --blocks 4
run "rejects a restore image below the restore bounds" fail \
    "$SCRIPT" --restore "${WORK}/restore-below-bounds.uf2" --mount "${MNT}"

echo "== Saved-image validation (--validate, no board)"

run "validates a saved dump without a board or mount" ok \
    "$SCRIPT" --validate "${WORK}/restore-ok.uf2"
if grep -q 'would be accepted by --restore' "${WORK}/last.log"; then
    ok "the validate output says --restore would accept it"
else
    bad "the validate output says --restore would accept it"
fi

run "rejects a saved dump with a foreign family" fail \
    "$SCRIPT" --validate "${WORK}/restore-seeed-usb-id.uf2"

run "rejects a saved dump past the restore bounds" fail \
    "$SCRIPT" --validate "${WORK}/restore-past-bounds.uf2"

echo "== Backups"

BACKUPS="${WORK}/backups"
mkdir -p "${BACKUPS}"
run "backs up a complete dump" ok env PATH="${FAKEBIN}:${PATH}" \
    "$SCRIPT" --backup-only left --mount "${MNT}" --backup-dir "${BACKUPS}"
first=""
for dir in "${BACKUPS}"/*/; do
    [[ -d "${dir}" ]] || continue
    dir="${dir%/}"
    if [[ -z "${first}" || "${dir}" < "${first}" ]]; then
        first="${dir}"
    fi
done
if [[ -n "${first}" ]] && verify_manifest "${first}" \
    && [[ -f "${first}/CURRENT.UF2" && -f "${first}/INFO_UF2.TXT" ]]; then
    ok "the first backup verifies against its manifest"
else
    bad "the first backup verifies against its manifest"
fi

run "backs up again at the same second and side" ok env PATH="${FAKEBIN}:${PATH}" \
    "$SCRIPT" --backup-only left --mount "${MNT}" --backup-dir "${BACKUPS}"
count=0
verified=0
for dir in "${BACKUPS}"/*/; do
    [[ -d "${dir}" ]] || continue
    count=$((count + 1))
    if verify_manifest "${dir%/}"; then
        verified=$((verified + 1))
    fi
done
if [[ "${count}" == "2" && "${verified}" == "2" ]]; then
    ok "two same-second backups keep independent verified pairs"
else
    bad "two same-second backups keep independent verified pairs (dirs=${count}, verified=${verified})"
fi

WARN_MNT="${WORK}/warn-mount"
uf2gen "${WORK}/dump-seeed-usb-id.uf2" --blocks 40 --family "${SEEED_USB_ID}"
make_mount "${WARN_MNT}" "${WORK}/dump-seeed-usb-id.uf2"
run "a backup-only run warns when --restore would reject the dump" ok env PATH="${FAKEBIN}:${PATH}" \
    "$SCRIPT" --backup-only left --mount "${WARN_MNT}" --backup-dir "${WORK}/warn-backups"
if grep -q 'would not pass --restore validation' "${WORK}/last.log"; then
    ok "the warning names the restore validation"
else
    bad "the warning names the restore validation"
fi

echo "== Flash path"

FLASH_MNT="${WORK}/flash-mount"
uf2gen "${WORK}/dump-ok.uf2" --blocks 40
make_mount "${FLASH_MNT}" "${WORK}/dump-ok.uf2"

uf2gen "${DIST}/cornix_left.uf2"
run "flashes after a backup that passes restore validation" ok env PATH="${FAKEBIN}:${PATH}" \
    "$SCRIPT" left --mount "${FLASH_MNT}" --backup-dir "${WORK}/flash-backups"
if [[ -f "${FLASH_MNT}/cornix_left.uf2" ]]; then
    ok "the firmware image lands on the bootloader volume"
else
    bad "the firmware image lands on the bootloader volume"
fi

BAD_MNT="${WORK}/bad-mount"
make_mount "${BAD_MNT}" "${WORK}/dump-seeed-usb-id.uf2"
run "refuses to flash when the dump fails restore validation" fail env PATH="${FAKEBIN}:${PATH}" \
    "$SCRIPT" left --mount "${BAD_MNT}" --backup-dir "${WORK}/bad-backups"
if compgen -G "${BAD_MNT}/*.uf2" >/dev/null 2>&1; then
    bad "nothing is copied to the bootloader volume on a failed validation"
else
    ok "nothing is copied to the bootloader volume on a failed validation"
fi

echo
printf '%d passed, %d failed\n' "${PASS}" "${FAIL}"
if (( FAIL > 0 )); then
    printf 'failed cases:\n'
    printf '  - %s\n' "${FAILED[@]}"
    exit 1
fi
