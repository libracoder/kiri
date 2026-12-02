# Guest kernel source offer

The Kiri guest kernel is Linux under GPL-2.0-only, and the guest initial
ramdisk includes user-space ext4 filesystem repair and resize tools from
`e2fsprogs` (GPL-2.0-or-later and LGPL-2.0-or-later) and `util-linux`
(`libblkid`, LGPL-2.1-or-later; `libuuid`, BSD-3-Clause). For every Kiri
release, the complete corresponding source for the bundled kernel and guest
filesystem tools is available from the same download site as the release:

`https://download.runkiri.com/Kiri-VERSION-kernel-source.tar.xz`

Replace `VERSION` with the Kiri release version. The archive contains the exact
upstream Linux release, all Kiri patches already applied, the kernel
configuration, the build inputs, and the exact upstream `e2fsprogs` and
`util-linux` source archives (with the Alpine package build metadata used for
the guest binaries). It is also reproducible from this checkout with:

```sh
scripts/ci/kernel-source.sh target/Kiri-VERSION-kernel-source.tar.xz
```

This offer to provide the corresponding source is valid for three years from
the date of each release. The guest kernel and guest filesystem tools are
separate works from the Apache-2.0 Kiri application.
