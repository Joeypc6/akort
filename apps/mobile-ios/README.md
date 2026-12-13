# Akort iOS (SwiftUI)

Native SwiftUI mobile command center for Akort, targeting iOS 18+ and consuming the shared Rust client (`crates/akort-mobile-ffi`) via UniFFI (`0.33.0`, Rust `1.100.1`, edition `2024`).

## Layout

- `Project.yml` — XcodeGen project definition (`Akort` app + `AkortUITests`).
- `Package.swift` — SwiftPM manifest for syntax checks and non-simulator builds.
- `Akort/Theme/AkortTokens.swift` — 7-level OLED color ladder, typography, HIG dimensions, 7 agent states + `Reconnecting` overlay badge, and the Pin Block vector mark.
- `Akort/Bridge/AkortBridge.swift` — Swift protocol and `@MainActor` `AkortMobileStore` wrapping `AkortMobileFFI` (`BackendMode`, `RecoveryBatch` revision-ordered projection, `AccountLifecycleStatus`, `FallbackPolicy`, `FailbackPolicy`, offline outbox).
- `Akort/AkortApp.swift` — Entry point and 4-tab root (`Missions · Tree · Needs you · Settings`).
- `Akort/Views/` — Boards `301`–`306` (`MissionsView`, `ThreadView`, `TreeOutlineView`, `InboxView`, `SettingsView`, `AccountsView`).
- `Akort/Localizable.xcstrings` — Localized string catalog.
- `AkortUITests/` — `CommandCenterTests.swift` and `RoutingTests.swift`.

## Generating UniFFI Swift Bindings and XCFramework

Build the static libraries for device and simulator from the workspace root, generate Swift bindings into `Akort/Generated/` (kept out of handwritten views), and package `AkortMobileFFI.xcframework`:

```bash
RUSTUP_TOOLCHAIN=1.100.1 cargo build --release -p akort-mobile-ffi --target aarch64-apple-ios
RUSTUP_TOOLCHAIN=1.100.1 cargo build --release -p akort-mobile-ffi --target aarch64-apple-ios-sim

RUSTUP_TOOLCHAIN=1.100.1 cargo run -p akort-mobile-ffi --bin uniffi-bindgen -- \
  generate --library target/aarch64-apple-ios-sim/release/libakort_mobile_ffi.a \
  --language swift \
  --out-dir apps/mobile-ios/Akort/Generated

xcodebuild -create-xcframework \
  -library target/aarch64-apple-ios/release/libakort_mobile_ffi.a \
  -headers apps/mobile-ios/Akort/Generated \
  -library target/aarch64-apple-ios-sim/release/libakort_mobile_ffi.a \
  -headers apps/mobile-ios/Akort/Generated \
  -output apps/mobile-ios/Frameworks/AkortMobileFFI.xcframework
```

## Generating the Xcode Project and Running Tests

```bash
cd apps/mobile-ios
xcodegen generate

xcodebuild test \
  -scheme Akort \
  -destination "platform=iOS Simulator,id=$SIMULATOR_UDID" \
  -only-testing:AkortUITests
```

Set `AKORT_BACKEND_MODE=shadow` for deterministic Shadow tests or `AKORT_BACKEND_MODE=grpc` with `AKORT_GRPC_ENDPOINT` for isolated gRPC fixture parity runs.
