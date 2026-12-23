<img src="assets/icon.svg" width="64" height="64" alt="">

# WabooCast

Permite castear archivos multimedia a AndroidTV.

Created in [T3 Code](https://t3.codes).

## Project layout

- [Rust server](server/src/) ? [main.rs](server/src/main.rs) handles startup and HTTP routes. [websocket.rs](server/src/websocket.rs) handles live playback and queue updates. [tests.rs](server/src/tests.rs) exercises the server end to end.
- [Web controller and Watch Party](server/web/) ? embedded in the Rust binary at build time.
- [Android TV client](android/app/src/main/java/com/waboocast/tv/) ? player, discovery and server communication.
- [Brand guide](docs/WabooCast-marca.html) and [shared artwork](assets/).

## Local checks

From the repository root in PowerShell, run these checks with Rust, Node.js, the Android SDK and a JDK installed.

```powershell
cargo test
cargo build --release
node --check server/web/app.js
node --check server/tests/watch-party.test.cjs
node --test server/tests/watch-party.test.cjs
.\android\gradlew.bat -p android testDebugUnitTest assembleDebug
```
