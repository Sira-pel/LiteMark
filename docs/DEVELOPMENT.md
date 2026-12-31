# Development

## Build from source

Requires Rust 1.100 or newer (stable). GPUI needs it, so an older toolchain will not compile this tree.

```bash
sudo apt update
sudo apt install -y build-essential pkg-config libxkbcommon-dev libxkbcommon-x11-dev libxcb1-dev libfreetype6-dev
cargo build
cargo test
cargo run --release
```

`libxkbcommon-x11-dev` is required at link time. It provides the unversioned `libxkbcommon-x11.so`.

## Checking a refactor

Two checks show that moving code around changed nothing a user would notice.

- **What the editor draws.** `cargo test` compares sample notes, in both views, with the records in `src/frame_records/` (on Linux only). When a change is meant to look different, write the records again and read their diff before committing it:

  ```bash
  UPDATE_FRAME_RECORDS=1 cargo test frame_record
  ```

  The records hold what `prepaint` hands to `paint`, not what `paint` then does with it. Before refactoring `paint` in `src/ui/text_editor.rs`, add a check of what it draws.

- **Speed.** `scripts/speed-check.sh` builds `origin/main` and your branch in release mode and runs the same benchmarks on both in turn. It exits with 1 when something got slower. It needs Python 3. For the whole app in a real window, also compare `litemark --speed-test` from both release builds.

## Runtime requirements (Linux)

- A GPU with a Vulkan driver (`libvulkan1`), or else one with OpenGL ES (`libegl1`).
- X11 or Wayland (`libwayland-client0` on Wayland).
- `libxcb1`, `libxkbcommon0`, and `libxkbcommon-x11-0`.
- Fontconfig (`libfontconfig1`) and FreeType (`libfreetype6`).
- `xdg-desktop-portal` and either `xdg-desktop-portal-gnome` or `xdg-desktop-portal-gtk` for file dialogs.

## Packaging

- Windows: `powershell scripts/build-windows.ps1` (needs Rust and Inno Setup 6).
- macOS: `bash scripts/build-macos.sh` (needs Rust and Xcode command line tools).
- Linux `.deb` (amd64): `bash scripts/build-deb.sh`. `dpkg-dev` must be installed so the script can run `dpkg-shlibdeps`. The version comes from `Cargo.toml`.

  ```bash
  sudo apt install -y dpkg-dev
  bash scripts/build-deb.sh
  sudo apt install ./build/litemark_*_amd64.deb
  ```

The `.deb` recommends `xdg-desktop-portal` and a GTK or GNOME portal backend, which the open and save dialogs use.

## Releasing

Use plain `0.x.y` versions while in beta. Do not tick GitHub's "pre-release" box: the in-app update check only sees the latest non-pre-release. The update check ignores `-beta` style suffixes, so avoid them in version numbers.

1. Set `version` in `Cargo.toml` and `Cargo.lock`, commit it and push it to `main`. Wait for CI, macOS included: the release builds the Apple silicon app on an Intel Mac, which can't run its tests.
2. Tag the commit and push the tag:

   ```bash
   git tag v0.9.1
   git push origin v0.9.1
   ```

The [release workflow](../.github/workflows/release.yml) checks that the tag matches `Cargo.toml`, builds the packages for every platform, and publishes a GitHub Release with the installers and SHA-256 checksums attached. It also uploads fixed-name copies so the README download links always resolve.

GitHub sometimes has no macOS machine free and cancels that job after 15 minutes. The [re-run workflow](../.github/workflows/rerun-macos.yml) starts it again once. If that fails too, open the run and choose **Re-run failed jobs**.

To try a release build without publishing anything, open **Actions → Release → Run workflow** and pick a branch. It builds and tests the installers for every platform and keeps them as workflow artifacts, but skips the tag check and the publish job, so no tag or GitHub Release is created. The button appears once this workflow is on `main`.
