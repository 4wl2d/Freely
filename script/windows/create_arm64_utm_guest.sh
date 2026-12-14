#!/bin/bash
set -euo pipefail

usage() {
    echo 'Usage: create_arm64_utm_guest.sh ABSOLUTE_WINDOWS_ARM64_ISO MICROSOFT_SHA256 [ABSOLUTE_UTM_GUEST_TOOLS_ISO]'
}

if [[ ${1:-} == --help ]]; then
    usage
    exit 0
fi
if [[ $# -lt 2 || $# -gt 3 ]]; then
    usage >&2
    exit 2
fi

windows_iso=$1
expected_sha256=$2
guest_tools_iso=${3:-}

if [[ $windows_iso != /* || ! -f $windows_iso || ! -r $windows_iso ]]; then
    echo 'Use the absolute path to a readable Windows Arm64 ISO.' >&2
    exit 2
fi
if [[ ! $expected_sha256 =~ ^[[:xdigit:]]{64}$ ]]; then
    echo 'Use the 64-character SHA-256 published by Microsoft for this Arm64 ISO.' >&2
    exit 2
fi
if [[ -n $guest_tools_iso && ( $guest_tools_iso != /* || ! -f $guest_tools_iso || ! -r $guest_tools_iso ) ]]; then
    echo 'Use the absolute path to a readable UTM Guest Tools ISO.' >&2
    exit 2
fi
if [[ $(uname -s) != Darwin || $(uname -m) != arm64 || ! -f /Applications/UTM.app/Contents/Resources/UTM.sdef ]]; then
    echo 'This helper requires Apple Silicon macOS with UTM in /Applications.' >&2
    exit 1
fi

windows_receipt=$(/usr/bin/shasum -a 256 < "$windows_iso")
expected_sha256=$(printf '%s' "$expected_sha256" | LC_ALL=C tr '[:upper:]' '[:lower:]')
if [[ ${windows_receipt%% *} != "$expected_sha256" ]]; then
    echo 'Windows Arm64 ISO SHA-256 does not match the Microsoft receipt.' >&2
    exit 1
fi
printf 'Windows Arm64 ISO SHA-256: %s\n' "$expected_sha256"
if [[ -n $guest_tools_iso ]]; then
    tools_receipt=$(/usr/bin/shasum -a 256 < "$guest_tools_iso")
    printf 'UTM Guest Tools ISO SHA-256: %s\n' "${tools_receipt%% *}"
fi

# UTM 5.0.9 (132) exposes all fields below in its QEMU scripting dictionary.
/usr/bin/osascript - "$windows_iso" "$guest_tools_iso" <<'APPLESCRIPT'
on run argv
    set windowsISO to POSIX file (item 1 of argv)
    set toolsPath to item 2 of argv
    if toolsPath is not "" then set toolsISO to POSIX file toolsPath
    set guestName to "Freely Windows 11 ARM64 QA"

    tell application "/Applications/UTM.app"
        if (count of (every virtual machine whose name is guestName)) > 0 then error "The Freely QA guest already exists."
        set toolsDrive to {removable:true, interface:USB}
        if toolsPath is not "" then set toolsDrive to {removable:true, interface:USB, source:toolsISO}
        set guestDrives to {{removable:true, interface:USB, source:windowsISO}, {guest size:81920, raw:false, interface:NVMe}, toolsDrive}
        set guestNetwork to {{hardware:"virtio-net-pci", mode:shared}}
        set guestDisplay to {{hardware:"virtio-ramfb-gl", dynamic resolution:false, native resolution:false}}
        -- The installed dictionary resolves "serial ports" to the serial-port class (SeRi).
        -- SrPt is the QEMU configuration property code.
        set guestConfig to {name:guestName, architecture:"aarch64", machine:"virt", hypervisor:true, ¬
            cpu cores:4, memory:8192, uefi:true, tpm:true, rtc local time:true, ¬
            drives:guestDrives, network interfaces:guestNetwork, displays:guestDisplay, «class SrPt»:{}}
        set guest to make new virtual machine with properties {backend:qemu, configuration:guestConfig}
        return id of guest
    end tell
end run
APPLESCRIPT
