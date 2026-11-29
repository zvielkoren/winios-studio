#!/usr/bin/env bash
# Create a macOS VM on a Proxmox VE host for WinIOS Studio.
#
# Run on the Proxmox host as root:
#   curl -fsSLO https://raw.githubusercontent.com/zvielkoren/winios-studio/main/deploy/proxmox/create-macos-vm.sh
#   bash create-macos-vm.sh            # see --help for options
#
# What it does:
#   1. downloads the OpenCore boot ISO from github.com/LongQT-sea/OpenCore-ISO (MIT,
#      supports macOS up to 26 Tahoe on Intel and AMD hosts),
#   2. downloads the macOS recovery image from Apple's recovery servers and checks
#      it against Apple's chunklist (SHA-256 per chunk),
#   3. creates the VM with `qm` (q35, OVMF without Secure Boot, VirtIO disk and
#      network, a CPU model macOS accepts).
# You then install macOS from the VM's Proxmox console (see the printed steps).
#
# macOS licensing: Apple's macOS EULA only permits running macOS on Apple-branded
# hardware. This script does not contain macOS; it fetches the recovery image from
# Apple's servers when you run it. You are responsible for license compliance.

set -euo pipefail

VMID="${VMID:-}"
NAME="${NAME:-macos-winios}"
MACOS="${MACOS:-tahoe}"
CORES="${CORES:-4}"
MEMORY_MB="${MEMORY_MB:-8192}"
DISK_GB="${DISK_GB:-128}"
STORAGE="${STORAGE:-local-lvm}"
ISO_STORAGE="${ISO_STORAGE:-local}"
BRIDGE="${BRIDGE:-vmbr0}"
OPENCORE_URL="${OPENCORE_URL:-}"
CPU_MODEL="${CPU_MODEL:-}"
WORK_DIR="${WORK_DIR:-/var/tmp/winios-macos}"
START=0
ASSUME_YES=0

usage() {
  cat <<EOF
Usage: bash create-macos-vm.sh [options]

  --vmid N           VM id (default: next free id)
  --name NAME        VM name (default: $NAME)
  --macos NAME       tahoe | sequoia | sonoma | ventura | monterey (default: $MACOS)
  --cores N          CPU cores, a power of two (default: $CORES)
  --memory MB        RAM in MiB (default: $MEMORY_MB)
  --disk GB          system disk size (default: $DISK_GB)
  --storage ID       storage for the VM disks (default: $STORAGE)
  --iso-storage ID   storage with 'iso' content for the boot images (default: $ISO_STORAGE)
  --bridge NAME      network bridge (default: $BRIDGE)
  --cpu MODEL        QEMU -cpu value (default: picked from the host CPU)
  --start            start the VM when done
  -y, --yes          do not ask for confirmation
  -h, --help         this help

Every option can also be given as an environment variable (VMID, NAME, MACOS, CORES,
MEMORY_MB, DISK_GB, STORAGE, ISO_STORAGE, BRIDGE, CPU_MODEL, OPENCORE_URL).

macOS 26 Tahoe is the last macOS release for Intel Macs, so it is the newest macOS
that runs in a VM on a PC server.
EOF
}

die() { echo "error: $*" >&2; exit 1; }
info() { echo "==> $*"; }

while [[ $# -gt 0 ]]; do
  case "$1" in
    --vmid) VMID="$2"; shift 2 ;;
    --name) NAME="$2"; shift 2 ;;
    --macos) MACOS="$2"; shift 2 ;;
    --cores) CORES="$2"; shift 2 ;;
    --memory) MEMORY_MB="$2"; shift 2 ;;
    --disk) DISK_GB="$2"; shift 2 ;;
    --storage) STORAGE="$2"; shift 2 ;;
    --iso-storage) ISO_STORAGE="$2"; shift 2 ;;
    --bridge) BRIDGE="$2"; shift 2 ;;
    --cpu) CPU_MODEL="$2"; shift 2 ;;
    --start) START=1; shift ;;
    -y|--yes) ASSUME_YES=1; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; die "unknown option: $1" ;;
  esac
done

# Board ids whose recovery serves each release (same table as WinIOS's vm-engine).
case "$MACOS" in
  monterey) BOARD_ID="Mac-E43C1C25D4880AD6"; OS_TYPE="default" ;;
  ventura)  BOARD_ID="Mac-B4831CEBD52A0C4C"; OS_TYPE="default" ;;
  sonoma)   BOARD_ID="Mac-827FAC58A8FDFA22"; OS_TYPE="default" ;;
  sequoia)  BOARD_ID="Mac-937A206F2EE63C01"; OS_TYPE="default" ;;
  tahoe)    BOARD_ID="Mac-CFF7D910A743CAAF"; OS_TYPE="latest" ;;
  *) die "unsupported --macos '$MACOS' (tahoe, sequoia, sonoma, ventura, monterey)" ;;
esac

for n in CORES MEMORY_MB DISK_GB; do
  [[ "${!n}" =~ ^[0-9]+$ ]] || die "$n must be a number"
done
(( CORES > 0 && (CORES & (CORES - 1)) == 0 )) \
  || die "--cores must be a power of two (1, 2, 4, 8, 16...); macOS does not boot otherwise"

echo "macOS licensing: Apple's macOS EULA only permits running macOS on Apple-branded"
echo "hardware. This script downloads macOS recovery from Apple's servers on your request;"
echo "you are responsible for license compliance."
echo

# ---------------------------------------------------------------------------
# Preconditions
# ---------------------------------------------------------------------------
[[ $EUID -eq 0 ]] || die "run as root on the Proxmox host"
for cmd in qm pvesh pvesm; do
  command -v "$cmd" >/dev/null || die "'$cmd' not found - run this on a Proxmox VE host"
done

# CPU model (github.com/LongQT-sea/OpenCore-ISO, "CPU"): a named Skylake model is
# faster than `host` and is what macOS expects; older Intel CPUs use Haswell-noTSX
# with an earlier stepping. vendor=GenuineIntel lets AMD hosts boot macOS.
CPU_FLAGS="$(grep -m1 '^flags' /proc/cpuinfo || true)"
has_flag() { [[ " $CPU_FLAGS " == *" $1 "* ]]; }
if grep -q GenuineIntel /proc/cpuinfo; then
  has_flag vmx || die "VT-x is not available - enable it in the BIOS"
  VENDOR=Intel
elif grep -q AuthenticAMD /proc/cpuinfo; then
  has_flag svm || die "AMD-V is not available - enable SVM in the BIOS"
  VENDOR=AMD
else
  die "unknown CPU vendor (Intel or AMD x86-64 required)"
fi
has_flag avx2 || die "the CPU has no AVX2; macOS 13 and later need it (Haswell / Zen or newer)"
if [[ -z "$CPU_MODEL" ]]; then
  if has_flag avx512f && has_flag clflushopt; then
    CPU_MODEL="Skylake-Server-v4,vendor=GenuineIntel"
  elif has_flag clflushopt && has_flag rdseed && has_flag adx; then
    CPU_MODEL="Skylake-Client-v4,vendor=GenuineIntel"
  else
    CPU_MODEL="Haswell-noTSX,vendor=GenuineIntel,stepping=3"
  fi
fi

[[ -n "$VMID" ]] || VMID="$(pvesh get /cluster/nextid)"
[[ "$VMID" =~ ^[0-9]+$ ]] || die "--vmid must be a number"
if qm status "$VMID" >/dev/null 2>&1; then
  die "VM $VMID already exists - pick another --vmid"
fi
pvesm status --content images | awk 'NR>1{print $1}' | grep -qx "$STORAGE" \
  || die "storage '$STORAGE' does not exist or cannot hold VM disks (see: pvesm status)"
pvesm status --content iso | awk 'NR>1{print $1}' | grep -qx "$ISO_STORAGE" \
  || die "storage '$ISO_STORAGE' does not exist or has no 'iso' content (see: pvesm status)"
ip link show "$BRIDGE" >/dev/null 2>&1 || die "network bridge '$BRIDGE' not found"

ISO_DIR="$(dirname "$(pvesm path "$ISO_STORAGE:iso/winios-probe.iso")")"
[[ -d "$ISO_DIR" ]] || die "cannot find the directory of storage '$ISO_STORAGE' ($ISO_DIR)"

cat <<EOF
Creating VM $VMID ($NAME):
  macOS          $MACOS (recovery board $BOARD_ID)
  CPU            $VENDOR host, -cpu $CPU_MODEL
  cores / RAM    $CORES cores, $MEMORY_MB MiB
  disk           ${DISK_GB}G on $STORAGE
  boot images    $ISO_DIR
  network        VirtIO on $BRIDGE
EOF
if [[ $ASSUME_YES -eq 0 ]]; then
  read -r -p "Continue? [y/N] " answer
  [[ "$answer" =~ ^[Yy]$ ]] || die "cancelled"
fi

missing=()
command -v curl >/dev/null || missing+=(curl)
command -v python3 >/dev/null || missing+=(python3)
command -v dmg2img >/dev/null || missing+=(dmg2img)
if [[ ${#missing[@]} -gt 0 ]]; then
  info "installing ${missing[*]}"
  apt-get update -qq
  apt-get install -y -qq "${missing[@]}"
fi

mkdir -p "$WORK_DIR/$MACOS"

# ---------------------------------------------------------------------------
# OpenCore
# ---------------------------------------------------------------------------
if [[ -z "$OPENCORE_URL" ]]; then
  info "looking up the latest OpenCore-ISO release"
  OPENCORE_URL="$(curl -fsSL https://api.github.com/repos/LongQT-sea/OpenCore-ISO/releases/latest \
    | python3 -c 'import json,sys; print(next(a["browser_download_url"] for a in json.load(sys.stdin)["assets"] if a["name"].endswith(".iso")))')" \
    || die "could not find the OpenCore-ISO release; set OPENCORE_URL"
fi
OC_FILE="$(basename "$OPENCORE_URL")"
if [[ -s "$ISO_DIR/$OC_FILE" ]]; then
  info "using existing $OC_FILE"
else
  info "downloading $OPENCORE_URL"
  curl -fL --retry 3 -o "$ISO_DIR/$OC_FILE.part" "$OPENCORE_URL"
  mv "$ISO_DIR/$OC_FILE.part" "$ISO_DIR/$OC_FILE"
fi
info "OpenCore image sha256: $(sha256sum "$ISO_DIR/$OC_FILE" | cut -d' ' -f1)"

# ---------------------------------------------------------------------------
# macOS recovery from Apple
# ---------------------------------------------------------------------------
REC_FILE="macos-$MACOS-recovery.img"
if [[ -s "$ISO_DIR/$REC_FILE" ]]; then
  info "using existing $REC_FILE"
else
  info "downloading macOS $MACOS recovery from Apple"
  python3 - "$BOARD_ID" "$OS_TYPE" "$WORK_DIR/$MACOS" <<'PY'
"""Fetch BaseSystem.dmg + chunklist from Apple's recovery servers and verify it."""
import hashlib, os, struct, sys, urllib.error, urllib.request

board, os_type, out = sys.argv[1], sys.argv[2], sys.argv[3]
BASE = "http://osrecovery.apple.com"
UA = {"User-Agent": "InternetRecovery/1.0"}

def rhex(n):
    return os.urandom(n // 2).hex().upper()

req = urllib.request.Request(BASE + "/", headers=UA)
with urllib.request.urlopen(req, timeout=60) as r:
    cookies = r.headers.get_all("Set-Cookie") or []
session = next((c.split(";")[0] for c in cookies if c.startswith("session=")), None)
if not session:
    sys.exit("Apple's recovery server returned no session")

body = "\n".join([f"cid={rhex(16)}", "sn=00000000000000000", f"bid={board}",
                  f"k={rhex(64)}", f"fg={rhex(64)}", f"os={os_type}"]).encode()
req = urllib.request.Request(BASE + "/InstallationPayload/RecoveryImage", data=body,
                             headers={**UA, "Cookie": session, "Content-Type": "text/plain"})
with urllib.request.urlopen(req, timeout=60) as r:
    info = dict(line.split(": ", 1) for line in r.read().decode().splitlines() if ": " in line)
for key in ("AU", "AT", "CU", "CT"):
    if key not in info:
        sys.exit(f"recovery response is missing {key}")

def fetch(url, token, dest):
    have = os.path.getsize(dest) if os.path.exists(dest) else 0
    headers = {**UA, "Cookie": f"AssetToken={token}"}
    if have:
        headers["Range"] = f"bytes={have}-"
    req = urllib.request.Request(url, headers=headers)
    try:
        r = urllib.request.urlopen(req, timeout=120)
    except urllib.error.HTTPError as e:
        if e.code == 416:  # already complete from an earlier run
            return
        raise
    with r, open(dest, "ab" if have and r.status == 206 else "wb") as f:
        total = have + int(r.headers.get("Content-Length") or 0)
        done = have if r.status == 206 else 0
        while chunk := r.read(1 << 20):
            f.write(chunk)
            done += len(chunk)
            if total:
                print(f"\r  {os.path.basename(dest)}: {done >> 20} / {total >> 20} MiB", end="", flush=True)
    print()

dmg = os.path.join(out, "BaseSystem.dmg")
chunklist = os.path.join(out, "BaseSystem.chunklist")
if os.path.exists(chunklist):
    os.remove(chunklist)  # tiny; always take the current one
fetch(info["CU"], info["CT"], chunklist)
fetch(info["AU"], info["AT"], dmg)

data = open(chunklist, "rb").read()
if data[:4] != b"CNKL":
    sys.exit("chunklist has an unexpected format")
count, offset = struct.unpack_from("<Q", data, 0x0C)[0], struct.unpack_from("<Q", data, 0x14)[0]
with open(dmg, "rb") as f:
    for i in range(count):
        size, digest = struct.unpack_from("<I32s", data, offset + i * 36)
        if hashlib.sha256(f.read(size)).digest() != digest:
            os.remove(dmg)
            sys.exit(f"BaseSystem.dmg chunk {i} does not match Apple's chunklist - run the script again")
    if f.read(1):
        sys.exit("BaseSystem.dmg is longer than Apple's chunklist")
print(f"  verified {count} chunks against Apple's chunklist")
PY
  info "converting the recovery image"
  if ! dmg2img -i "$WORK_DIR/$MACOS/BaseSystem.dmg" -o "$ISO_DIR/$REC_FILE.part" >/dev/null; then
    info "dmg2img failed, trying qemu-img"
    qemu-img convert -f dmg -O raw "$WORK_DIR/$MACOS/BaseSystem.dmg" "$ISO_DIR/$REC_FILE.part"
  fi
  mv "$ISO_DIR/$REC_FILE.part" "$ISO_DIR/$REC_FILE"
fi

# ---------------------------------------------------------------------------
# VM
# ---------------------------------------------------------------------------
# OpenCore-ISO needs no Apple SMC device or kernel patches, only the CPU model.
# On Tahoe the emulated USB tablet can freeze the cursor, so it uses virtio-tablet.
ARGS="-cpu $CPU_MODEL"
TABLET=1
if [[ "$MACOS" == "tahoe" ]]; then
  ARGS+=" -device virtio-tablet"
  TABLET=0
fi

info "creating VM $VMID"
qm create "$VMID" \
  --name "$NAME" \
  --ostype l26 \
  --machine q35 \
  --bios ovmf \
  --efidisk0 "$STORAGE:1,efitype=4m,pre-enrolled-keys=0" \
  --sockets 1 --cores "$CORES" \
  --memory "$MEMORY_MB" --balloon 0 \
  --net0 "virtio,bridge=$BRIDGE,firewall=0" \
  --virtio0 "$STORAGE:$DISK_GB,cache=unsafe,discard=on" \
  --ide2 "$ISO_STORAGE:iso/$OC_FILE,media=cdrom" \
  --ide0 "$ISO_STORAGE:iso/$REC_FILE,cache=unsafe" \
  --boot "order=ide2;virtio0;ide0" \
  --tablet "$TABLET" \
  --agent 1 \
  --args "$ARGS" \
  --description "macOS $MACOS for WinIOS Studio (created by create-macos-vm.sh)"

OPEN_HINT="open VM $VMID -> Console and press Start"
if [[ $START -eq 1 ]]; then
  info "starting VM $VMID"
  qm start "$VMID"
  OPEN_HINT="open VM $VMID -> Console"
fi

cat <<EOF

Done. VM $VMID ($NAME) is ready.

Next, in the Proxmox web UI $OPEN_HINT:
  1. In the OpenCore menu choose the macOS recovery entry ("macOS Base System" or
     "Install macOS ..."), not "EFI".
  2. Disk Utility -> erase the largest disk as APFS, quit Disk Utility.
  3. Reinstall macOS onto it (1-2 hours). After each restart pick "macOS Installer",
     finally the disk you erased. Skip the Apple ID sign-in for now.
  4. Create your user account, then System Settings -> General -> Sharing -> Remote Login.
  5. Give the VM a fixed IP (DHCP reservation on your router).

Make SSH reachable from your PC - pick one:
  a) Nginx Proxy Manager (no open SSH port): next to NPM run the SSH bridge
     (deploy/ssh-bridge/compose.yaml) with MAC_SSH=<VM IP>:22, then add an NPM Proxy
     Host mac-ssh.example.com -> http://<bridge host>:8022 with Websockets Support.
  b) Cloudflare Tunnel only: Zero Trust -> Networks -> Tunnels -> Public hostnames,
     add mac-ssh.example.com with service type SSH and URL <VM IP>:22.
     For a) and b): WinIOS Studio -> Guided setup -> Remote Mac ->
     "Cloudflare Tunnel / Nginx Proxy Manager" -> that hostname.
  c) LAN / VPN / router port forward: WinIOS Studio -> Guided setup -> Remote Mac ->
     "Direct SSH" -> the address and port.
  Guide: https://github.com/zvielkoren/winios-studio/blob/main/deploy/README.md
WinIOS installs its SSH key and then turns off password login.

After macOS is installed you can detach the recovery image:  qm set $VMID --delete ide0
EOF
