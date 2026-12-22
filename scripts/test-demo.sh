#!/usr/bin/env bash
# Exercise the public image-only commands against the downloadable fixture.
set -euo pipefail

cd "$(dirname "$0")/.."
image=demo/demo.img
before=$(sha256sum "$image")

winet4() {
    cargo run --quiet --locked --bin winet4 -- "$1" "$image" "$2"
}

winet4 ls / | grep -E '  hello\.txt$' >/dev/null
winet4 cat /hello.txt | cmp - <(printf 'Hello from ext4!\n')
winet4 cat /link_to_hello.txt | cmp - <(printf 'Hello from ext4!\n')
winet4 cat /café.txt | cmp - <(printf 'Hello from ext4!\n')
winet4 cat /projects/deepdir/readme.md | cmp - <(printf 'Mixed case content 12345')
winet4 ls /many_files | awk '{print $NF}' | cmp - <(printf 'file_%04d.txt\n' {0..249})
printf '%s\n' "$before" | sha256sum --check -
