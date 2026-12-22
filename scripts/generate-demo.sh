#!/usr/bin/env bash
# Rebuild demo/demo.img on Linux without mounting anything. The tracked image
# was built with e2fsprogs 1.47.2. Other versions may format it differently.
set -euo pipefail

cd "$(dirname "$0")/../demo"
work=$(mktemp -d "$PWD/.build.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cd "$work"
umask 022
export E2FSPROGS_FAKE_TIME=1704067200 LC_ALL=C
uuid=2d098dd9-b842-4f6c-90ef-c14d41cd9dd8

truncate -s 512K demo.img
mke2fs -q -t ext4 -b 1024 -I 256 -N 320 -U "$uuid" -L WINET4_DEMO \
    -O none,extent,filetype,64bit,flex_bg,metadata_csum,dir_index,sparse_super,large_file \
    -E "root_owner=0:0,hash_seed=$uuid,lazy_itable_init=0" demo.img

printf 'Hello from ext4!\n' > hello.txt
printf 'Mixed case content 12345' > ReadMe.MD
{
    echo 'write hello.txt /hello.txt'
    echo 'symlink /link_to_hello.txt hello.txt'
    echo 'write hello.txt /café.txt'
    echo 'mkdir /Projects'
    echo 'mkdir /Projects/DeepDir'
    echo 'write ReadMe.MD /Projects/DeepDir/ReadMe.MD'
    echo 'mkdir /many_files'
    for i in {0..249}; do
        printf 'entry number %d' "$i" > "$i.txt"
        printf 'write %d.txt /many_files/file_%04d.txt\n' "$i" "$i"
    done
} | debugfs -w -f - demo.img >/dev/null

# Build a real htree directory index. e2fsck uses the current clock for
# lastcheck and write time, so reset both via a final debugfs write.
e2fsck -fyD demo.img >/dev/null
debugfs -w -R "set_super_value lastcheck @$E2FSPROGS_FAKE_TIME" demo.img
e2fsck -fn demo.img
mv demo.img ../demo.img
sha256sum ../demo.img
