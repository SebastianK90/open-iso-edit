#!/usr/bin/env bash
# Build small valid seed images into fuzz/corpus/open_image (needs xorriso and udftools).
set -euo pipefail
cd "$(dirname "$0")"
out=corpus/open_image
mkdir -p "$out"
src=$(mktemp -d)
mkdir -p "$src/dir/sub" "$src/Ünïcödé"
for i in $(seq 1 20); do echo "$i" > "$src/dir/f$i.txt"; done
echo hi > "$src/dir/sub/x" && echo u > "$src/Ünïcödé/日本語.txt"
ln -s ../dir/f1.txt "$src/dir/sub/link"
head -c 4096 /dev/zero > "$src/boot.img"
iso() { xorriso -as mkisofs -quiet "$@" "$src" 2>/dev/null; }
iso -o "$out/plain.iso"
iso -R -J -o "$out/rr-joliet.iso"
iso -J -b boot.img -no-emul-boot -o "$out/eltorito.iso"
# mkudffs cannot write UDF 2.50+ to a plain image file, so seeds stop at 2.01.
for rev in 0x0102 0x0201; do
  truncate -s 1M "$out/udf-$rev.img"
  mkudffs -b 2048 -r "$rev" "$out/udf-$rev.img" >/dev/null
done
ls -l "$out"
