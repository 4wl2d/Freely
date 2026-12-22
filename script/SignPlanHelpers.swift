// Bind the ad hoc Desktop helpers to one another, even when someone copies
// a genuine credential owner into a different bundle. This does not establish
// publisher identity. Developer ID distribution uses its own trust chain.
import CryptoKit
import Foundation
import Security

enum BindingError: Error {
    case invalidArguments, invalidBundle, signingFailed, missingCodeHash
}

func signHelper(_ bundle: URL, key: Data, entitlements: String?) throws -> Data {
    let plist = bundle.appendingPathComponent("Contents/Info.plist")
    guard var info = try PropertyListSerialization.propertyList(
        from: Data(contentsOf: plist), format: nil
    ) as? [String: Any] else { throw BindingError.invalidBundle }
    // Security checks this value against the running process, not a key
    // supplied by its parent or read from an unauthenticated manifest.
    info["FreelyPlanKey"] = key.base64EncodedString()
    try PropertyListSerialization.data(fromPropertyList: info, format: .xml, options: 0)
        .write(to: plist, options: .atomic)

    let signer = Process()
    signer.executableURL = URL(fileURLWithPath: "/usr/bin/codesign")
    var arguments = ["--force", "--options", "runtime", "--sign", "-", "--timestamp=none"]
    if let entitlements { arguments += ["--entitlements", entitlements] }
    signer.arguments = arguments + [bundle.path]
    try signer.run()
    signer.waitUntilExit()
    guard signer.terminationStatus == 0 else { throw BindingError.signingFailed }

    var code: SecStaticCode?
    var properties: CFDictionary?
    guard SecStaticCodeCreateWithPath(bundle as CFURL, [], &code) == errSecSuccess,
          let code,
          SecCodeCopySigningInformation(code, SecCSFlags(rawValue: kSecCSSigningInformation),
                                        &properties) == errSecSuccess,
          let hash = (properties as? [String: Any])?[kSecCodeInfoUnique as String] as? Data,
          hash.count == 20 else { throw BindingError.missingCodeHash }
    return hash
}

guard CommandLine.arguments.count == 3 else { throw BindingError.invalidArguments }
let contents = URL(fileURLWithPath: CommandLine.arguments[1]).appendingPathComponent("Contents")
let helpers = contents.appendingPathComponent("Helpers")
// Generate once, use once. The private key never leaves this process.
let signingKey = Curve25519.Signing.PrivateKey()
let publicKey = signingKey.publicKey.rawRepresentation
var hashes = Data()
for name in ["FreelyHost", "FreelySession", "FreelyPanel"] {
    let bundle = helpers.appendingPathComponent("\(name).app")
    hashes += try signHelper(bundle, key: publicKey,
                             entitlements: name == "FreelySession" ? CommandLine.arguments[2] : nil)
}
// Fixed-size record shared with freely-llm's macos_plan_admission::package.
let signature = try signingKey.signature(for: Data("Freely/Plan/v1\0".utf8) + hashes)
try (publicKey + hashes + signature).write(
    to: contents.appendingPathComponent("Resources/FreelyPlan.binding"), options: .withoutOverwriting)
