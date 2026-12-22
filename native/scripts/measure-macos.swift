import CoreGraphics
import Foundation

enum MeasurementError: Error {
    case noVisibleWindow(Int32)
    case processExited(Int32)
    case rssUnavailable
}

func hasVisibleWindow(for pid: Int32) -> Bool {
    let options: CGWindowListOption = [.optionOnScreenOnly, .excludeDesktopElements]
    let windows = CGWindowListCopyWindowInfo(options, kCGNullWindowID) as? [[String: Any]] ?? []
    return windows.contains { window in
        window[kCGWindowOwnerPID as String] as? Int32 == pid
            && window[kCGWindowLayer as String] as? Int == 0
    }
}

func rssKiB(for pid: Int32) throws -> Int {
    let ps = Process()
    let output = Pipe()
    ps.executableURL = URL(fileURLWithPath: "/bin/ps")
    ps.arguments = ["-p", String(pid), "-o", "rss="]
    ps.standardOutput = output
    try ps.run()
    ps.waitUntilExit()
    let data = output.fileHandleForReading.readDataToEndOfFile()
    let value = String(decoding: data, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    guard ps.terminationStatus == 0, let rss = Int(value) else {
        throw MeasurementError.rssUnavailable
    }
    return rss
}

func measure(executable: URL, arguments: [String]) throws -> (Double, Int) {
    let app = Process()
    app.executableURL = executable
    app.arguments = arguments
    let start = DispatchTime.now().uptimeNanoseconds
    try app.run()
    // Stop this benchmark child only. This cleanup does not test the Quit action.
    defer {
        if app.isRunning {
            app.terminate()
            for _ in 0..<20 where app.isRunning {
                Thread.sleep(forTimeInterval: 0.05)
            }
            if app.isRunning { kill(app.processIdentifier, SIGKILL) }
        }
        app.waitUntilExit()
    }

    let deadline = start + 15_000_000_000
    while DispatchTime.now().uptimeNanoseconds < deadline {
        guard app.isRunning else { throw MeasurementError.processExited(app.terminationStatus) }
        if hasVisibleWindow(for: app.processIdentifier) {
            let elapsed = Double(DispatchTime.now().uptimeNanoseconds - start) / 1_000_000
            Thread.sleep(forTimeInterval: 5)
            return (elapsed, try rssKiB(for: app.processIdentifier))
        }
        Thread.sleep(forTimeInterval: 0.01)
    }
    throw MeasurementError.noVisibleWindow(app.processIdentifier)
}

let args = CommandLine.arguments
guard args.count == 4, args[2] == "idle" || args[2] == "populated" else {
    fputs("Usage: measure-macos <release-binary> <idle|populated> <fixture-png>\n", stderr)
    exit(64)
}

let files = FileManager.default
let executable = URL(fileURLWithPath: args[1])
let fixture = URL(fileURLWithPath: args[3])
let directory = files.temporaryDirectory.appendingPathComponent(UUID().uuidString)

func run() throws {
    var appArguments: [String] = []
    if args[2] == "populated" {
        try files.createDirectory(at: directory, withIntermediateDirectories: false)
        appArguments = [directory.path]
    }
    defer {
        if args[2] == "populated" { try? files.removeItem(at: directory) }
    }
    if args[2] == "populated" {
        for index in 0..<24 {
            let name = String(format: "fixture-%02d.png", index)
            try files.copyItem(at: fixture, to: directory.appendingPathComponent(name))
        }
    }

    let attributes = try files.attributesOfItem(atPath: executable.path)
    print("release_bytes=\(attributes[.size] ?? "unknown") mode=\(args[2])")
    print("launch,window_visible_ms,rss_kib_after_5s")
    for index in 0..<6 {
        let (milliseconds, rss) = try measure(executable: executable, arguments: appArguments)
        let sample = index == 0 ? "first" : "warm-\(index)"
        print("\(sample),\(String(format: "%.1f", milliseconds)),\(rss)")
    }
}

do {
    try run()
} catch {
    fputs("Measurement incomplete (\(error)). Use an unlocked desktop with a visible WindowServer session.\n", stderr)
    exit(1)
}
