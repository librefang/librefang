Build the aarch64 Linux (glibc and musl) and Android CLI binaries with thin LTO, so releases stop going out without them.
  Fat LTO of the full CLI was killed on the 16 GB release runner during the final aarch64 link, while the x86_64, macOS and Windows builds completed and keep fat LTO (#8923) (@houko)
