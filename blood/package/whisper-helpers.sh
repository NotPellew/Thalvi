#!/usr/bin/env bash
# Packs the whisper.cpp helpers that `.github/scripts/whisper-helper HELPERS` has built on this system, as `whisper.blood` downloads them.
# Usage: whisper-helpers.sh HELPERS OUT. The same helpers give the same archives; their sizes and hashes, and those of the programs, are printed for the pins.
set -euo pipefail
helpers=$1
notices=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/whisper-helper-notices.txt
mkdir -p "$2"
out=$(cd "$2" && pwd)
case $(uname -s) in Linux) system=linux program=whisper-server ;; *) system=windows program=whisper-server.exe ;; esac
for build in cpu vulkan; do
  name=whisper-helper-$system-x64-$build
  cp "$notices" "$helpers/$build/THIRD-PARTY-NOTICES.txt"
  tar -C "$helpers/$build" --sort=name --owner=0 --group=0 --numeric-owner --mode=u=rwx,go=rx --mtime=@0 --transform "s,^,$name/," \
    -cf - LICENSE-whisper.cpp THIRD-PARTY-NOTICES.txt "$program" | gzip -9n > "$out/$name.tar.gz"
  echo "$name.tar.gz $(stat -c %s "$out/$name.tar.gz") $(sha256sum "$out/$name.tar.gz" | cut -d' ' -f1), $program in it $(sha256sum "$helpers/$build/$program" | cut -d' ' -f1)"
  # The oldest Linux that starts it has this version of the C library.
  if [[ $system == linux ]]; then objdump -T "$helpers/$build/$program" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n 1; fi
done
