#!/bin/sh
# Builds the dirty-page helper. gcc, no root, no external libraries beyond
# libc and pthreads (the userfaultfd/pagemap interfaces are kernel headers).
set -eu
cd "$(dirname "$0")"
gcc -O2 -Wall -Wextra -shared -fPIC -pthread -o libvictory_dirty.so dirty.c
echo "built $(pwd)/libvictory_dirty.so"
