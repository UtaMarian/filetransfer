# FileTransfer

Sends files and folders between Windows PCs and Android phones without internet: over
a network cable, Wi-Fi, direct Wi-Fi (no router) or, between PCs, Bluetooth.
64-bit Windows 10 and 11, Android 10 and newer.

## Download

Installers are on the [Releases page](https://github.com/UtaMarian/filetransfer/releases/latest).
`SHA256SUMS.txt` there lets you check a download: `Get-FileHash <file>`.

## Use

1. Install `FileTransfer-<version>-x64.msi` on PCs and `FileTransfer-<version>.apk` on phones,
   and open the app on both.
2. Choose files (or use Share > FileTransfer on the phone), choose the other device, press **Send**.
3. The first time, type the 6-digit code shown on the other device. Accept the files there.

If two PCs share no network, press **Connect without a router**. On a phone, press
**Not listed, or no router?** to join a PC's direct network or to use the phone's hotspot.

Phones save received files in `Download/FileTransfer`. The app must be open to receive;
a running transfer continues with the screen off.

## How files are protected

- Everything on the wire is encrypted and authenticated (Noise XX, ChaCha20-Poly1305).
  A changed byte ends the connection, which then resumes from the last good data.
- Originals are opened read-only. Windows locks them against changes while they are read;
  Android cannot, so there a change is detected and the file reported as not sent.
- A received file is collected in a `~*.ftpart` file, written to disk, read back past
  the Windows cache (Android: after asking the system to drop its cache) and compared with the sender's BLAKE3 hash. Only then does it get
  its real name. A mismatch is sent again, up to 3 times.
- Existing files are never overwritten; the new one becomes `name (1).ext`.
- Interrupted transfers reconnect by themselves for 90 seconds. After that, sending
  the same files again continues where it stopped.
- Contents, names, folders and modification times are kept. Links, permissions and
  alternate data streams are not transferred.

## Build

    cargo test -p ft-core                 # engine tests, about 10 s once compiled
    installer\build.ps1                   # program and dist\FileTransfer-<version>-x64.msi
    android\build.ps1 -Tools D:\Android   # dist\FileTransfer-<version>.apk

Needs Rust (MSVC) and WiX 5 (`dotnet tool install -g wix --version 5.0.2`).
The Android build needs a folder with `jdk` (17) and `sdk` (platform 36,
build-tools 35, NDK 28), and `rustup target add aarch64-linux-android
armv7-linux-androideabi x86_64-linux-android`. The version number is in `Cargo.toml`.

**Back up `android/signing`.** It holds the private key that signs the APK. Without it a
new version cannot update an installed one. Never publish it.

### Publish a new version

1. Change the version in `Cargo.toml`, run `cargo check` (updates `Cargo.lock`) and commit both.
2. Push a matching tag: `git tag v1.2.0`, then `git push origin main v1.2.0`.

GitHub Actions then runs the tests, builds the installers and publishes them as a release.
The APK needs two repository secrets (Settings > Secrets and variables > Actions):
`ANDROID_KEYSTORE_BASE64`, the file `android/signing/release.jks` as Base64, and
`ANDROID_KEYSTORE_PASSWORD`, the password in `keystore.properties`. Without them only
the Windows installer is published.

| Folder | Content |
|---|---|
| `crates/core` | Engine: discovery, pairing, encryption, transfer, Bluetooth, Wi-Fi Direct |
| `crates/app` | The window (egui) |
| `crates/cli` | `ft-cli`, a command line version for tests and scripts |
| `crates/android` | Connects the engine to the Android app |
| `android` | The Android app (Kotlin, Jetpack Compose) and its build script |
| `installer` | MSI definition, icon, build script |

The app listens on TCP 47821 and UDP 47820. Settings, the PC's private key and the
history are in `%APPDATA%\FileTransfer`; uninstalling leaves them there.
