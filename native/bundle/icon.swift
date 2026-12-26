// Draws the icon of the native app. Usage: swift icon.swift <logo.svg> <icon.iconset>
//
// The logo has white lines, so it stands on a dark plate. The icon of the Tauri app
// has none, which tells the two apart in the Dock.
import AppKit

let arguments = CommandLine.arguments
guard arguments.count == 3, let logo = NSImage(contentsOfFile: arguments[1]) else {
  FileHandle.standardError.write(Data("Usage: icon.swift <logo.svg> <icon.iconset>\n".utf8))
  exit(1)
}
let folder = URL(fileURLWithPath: arguments[2], isDirectory: true)

/// Proportions of Apple's icon grid, on which a plate of 824 has a canvas of 1024.
func draw(pixels: Int) throws -> Data {
  guard
    let bitmap = NSBitmapImageRep(
      bitmapDataPlanes: nil, pixelsWide: pixels, pixelsHigh: pixels, bitsPerSample: 8,
      samplesPerPixel: 4, hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
      bytesPerRow: 0, bitsPerPixel: 0),
    let context = NSGraphicsContext(bitmapImageRep: bitmap)
  else { throw CocoaError(.fileWriteUnknown) }
  NSGraphicsContext.saveGraphicsState()
  defer { NSGraphicsContext.restoreGraphicsState() }
  NSGraphicsContext.current = context
  context.imageInterpolation = .high

  let unit = CGFloat(pixels) / 1024
  let plate = NSRect(x: 100 * unit, y: 100 * unit, width: 824 * unit, height: 824 * unit)
  let shape = NSBezierPath(roundedRect: plate, xRadius: 185 * unit, yRadius: 185 * unit)
  let top = NSColor(deviceRed: 0.20, green: 0.21, blue: 0.25, alpha: 1)
  let bottom = NSColor(deviceRed: 0.08, green: 0.08, blue: 0.11, alpha: 1)
  NSGradient(starting: bottom, ending: top)?.draw(in: shape, angle: 90)
  logo.draw(in: plate.insetBy(dx: 122 * unit, dy: 122 * unit))

  guard let data = bitmap.representation(using: .png, properties: [:]) else {
    throw CocoaError(.fileWriteUnknown)
  }
  return data
}

try FileManager.default.createDirectory(at: folder, withIntermediateDirectories: true)
for points in [16, 32, 128, 256, 512] {
  try draw(pixels: points).write(to: folder.appendingPathComponent("icon_\(points)x\(points).png"))
  try draw(pixels: points * 2)
    .write(to: folder.appendingPathComponent("icon_\(points)x\(points)@2x.png"))
}
