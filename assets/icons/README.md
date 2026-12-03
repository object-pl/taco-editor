# Bundled images

| File | What | Source | Licence |
|---|---|---|---|
| `rustaco.png` | The Rustaco mark, a smiling taco, 480 x 360 RGBA | `docs/logo.png` in https://github.com/object-pl/rustaco (same owner) | MIT, the licence of the Rustaco repository |

The editor draws it in the top bar (`crates/taco-app/src/logo.rs`; the renderer keeps a copy resampled to the size it is shown at, so it is pixel exact at fractional scales), uses it as the window and taskbar icon on the desktop (`taco_app::icon_rgba`, 64 x 64 with transparent rows above and below) and as the Android launcher icon. The launcher icons in `apps/taco/android/app/src/main/res/mipmap-*` are this image fitted into a transparent square at 48, 72, 96, 144 and 192 pixels.

| File | What | Source | Licence |
|---|---|---|---|
| `taco.ico` | The icon of `taco.exe`, 7 sizes from 16 to 256 px (PNG frames), made from `rustaco.png` fitted into a transparent square | the same file as `assets/taco.ico` in `taco-installer` | MIT, as `rustaco.png` |
| `icon_res.rs` | Build-script helper that writes `taco.ico` into a `.res` file and hands it to the linker, so the build needs no resource compiler (`rc.exe`, `windres`, `llvm-rc`) and works in the cross build from Linux (`cargo xwin`) | `assets/icon_res.rs` of `taco-installer` | MIT |

`apps/taco/build.rs` calls the helper for MSVC targets; the window's own icon (title bar, taskbar, Alt+Tab) is set at run time from `rustaco.png` (`taco_app::icon_rgba`, 256 x 256).
