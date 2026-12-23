// swift-tools-version: 6.0
import PackageDescription

let package = Package(
    name: "WebTransport",
    platforms: [.iOS(.v16), .macOS(.v13)],
    products: [.library(name: "WebTransport", targets: ["WebTransport"])],
    targets: [
        // Both are made by scripts/build-swift-package.ts.
        .binaryTarget(name: "WebTransportFFI", path: "WebTransportFFI.xcframework"),
        .target(
            name: "WebTransportBindings",
            dependencies: ["WebTransportFFI"],
            swiftSettings: [.swiftLanguageMode(.v5)],
            linkerSettings: [
                .linkedFramework("Security"),
                .linkedFramework("CoreFoundation"),
                .linkedLibrary("iconv"),
            ]
        ),
        .target(name: "WebTransport", dependencies: ["WebTransportBindings"]),
        .testTarget(
            name: "WebTransportTests",
            dependencies: ["WebTransport"],
            // Made by scripts/test-bindings.ts.
            resources: [.copy("Certificates")]
        ),
    ]
)
