# 0001: No upstream Linux cyanrip binary

Date: 6 Dec 2026 · Status: **deferred by the maintainer (6 Dec 2026)**: don't bundle on Linux yet; use the system cyanrip (AUR 0.9.3.1 installed). Revisit at M7 packaging. **Update 12 Dec 2026:** decided in 0009: the Linux packages bundle the pinned cyanrip, built from source in CI (option 1 here).

## Finding

The plan says the AppImage bundles cyanrip. The latest cyanrip release
(v0.9.3.1, published 5 Jun 2024) ships only `cyanrip-win64.exe` and a source
tarball. There is no prebuilt Linux binary. The release is also two and a half
years old, which matters for the "development slows" risk in PLAN.md.

## Options

1. **Build cyanrip from the pinned source tarball in CI** for the AppImage
   (needs libcdio-paranoia, FFmpeg libs, libmusicbrainz/libcurl at build time;
   static or bundled `.so`s). The .deb depends on the distro `cyanrip` package.
   Recommended: same pinned version on both OSes, as the plan intends.
2. **Use the system cyanrip on Linux only** (Arch, Debian/Ubuntu packages) and
   skip bundling. Simpler, but the version varies by distro, so the log parser
   must handle several versions.
3. Check whether cyanrip's `master` has unreleased fixes worth pinning to a
   commit instead of v0.9.3.1 (to confirm in M1).

## Proposal

Option 1 for release builds, with option 2 allowed in development (the
`tools` crate already plans an "use system copy" setting). Decide in M1 after
testing the pinned version on the LG drives.
