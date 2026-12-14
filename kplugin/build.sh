#!/bin/bash
# Builds gvkdump.skprx inside the vitasdk image (called by scripts or by hand):
#   docker run --rm -v "$PWD":/k -w /k ghcr.io/vita-rust/vitasdk-rs:latest bash -lc ./build.sh
set -euo pipefail
arm-vita-eabi-gcc -Wl,-q -Wall -O2 -nostartfiles -nostdlib -o gvkdump.elf gvkdump.c \
  -ltaihenModuleUtils_stub -lSceIofilemgrForDriver_stub -lSceSysclibForDriver_stub
vita-elf-create -e exports.yml gvkdump.elf gvkdump.velf
vita-make-fself -c gvkdump.velf gvkdump.skprx
rm -f gvkdump.elf gvkdump.velf
ls -l gvkdump.skprx
