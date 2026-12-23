#if DEBUG
  import AppKit
  import ImageIO
  import UniformTypeIdentifiers

  /// Pictures a headless window at even steps of its animations' time, for a look at movement
  /// where there is no screen to film.
  ///
  /// A picture of a window draws each layer as it is set, never partway through an animation. So
  /// this stops the window's clock, moves it on a step at a time, and before each picture sets
  /// every animated layer to where its animation has it then. The steps are exact however long a
  /// picture takes. It sees Core Animation's animations only: SwiftUI's own are drawn at rest.
  @MainActor
  struct MotionRecorder {
    struct Request: Decodable {
      let directory: String
      let seconds: Double
      let framesPerSecond: Double
    }

    /// `motion.json`: how bright the filmed area is at each step, so that a movement too faint to
    /// see can be told from one that is not there.
    struct Summary: Encodable {
      struct Step: Encodable {
        let atSeconds: Double
        let brightness: Double
      }
      let steps: [Step]
    }

    let window: NSWindow
    /// The part of the window the strip and the GIF show, from its top left corner.
    let areaPt: CGRect

    func record(_ request: Request) async throws {
      guard let root = window.contentView?.superview?.layer else { return }
      let directory = URL(fileURLWithPath: request.directory)
      try FileManager.default.createDirectory(at: directory, withIntermediateDirectories: true)

      let start = root.convertTime(CACurrentMediaTime(), from: nil)
      root.speed = 0
      defer {
        root.speed = 1
        root.timeOffset = 0
      }
      var frames: [Frame] = []
      let count = max(2, Int((request.seconds * request.framesPerSecond).rounded()))
      for index in 0..<count {
        let atSeconds = Double(index) / request.framesPerSecond
        root.timeOffset = start + atSeconds
        CATransaction.flush()
        // Held only while the window is drawn: a layout with a layer partway through a turn
        // would move it, since a layer's frame is worked out from its transform.
        let taken = try await WindowPicture.take(of: window, posing: Self.holdAnimated)
        let name = String(format: "frame-%03d.png", index + 1)
        try taken.png.write(to: directory.appendingPathComponent(name))
        frames.append(try frame(of: taken, atSeconds: atSeconds))
      }
      try writeStrip(frames, to: directory.appendingPathComponent("strip.png"))
      try writeGIF(
        frames, secondsEach: 1 / request.framesPerSecond,
        to: directory.appendingPathComponent("motion.gif"))
      let summary = Summary(
        steps: frames.map { .init(atSeconds: $0.atSeconds, brightness: Self.brightness($0.image)) })
      try JSONEncoder().encode(summary).write(
        to: directory.appendingPathComponent("motion.json"), options: .atomic)
    }

    /// Sets every animated property under `root` to what its animation shows now, and returns
    /// what puts them all back.
    private static func holdAnimated(_ root: CALayer) -> () -> Void {
      var held: [(layer: CALayer, key: String, value: Any?)] = []
      func properties(_ animation: CAAnimation) -> [String] {
        if let group = animation as? CAAnimationGroup {
          return (group.animations ?? []).flatMap(properties)
        }
        // `transform.rotation.z` is held as the whole `transform`.
        let path = (animation as? CAPropertyAnimation)?.keyPath
        return path.flatMap { $0.split(separator: ".").first }.map { [String($0)] } ?? []
      }
      func visit(_ layer: CALayer) {
        let animated = (layer.animationKeys() ?? []).compactMap { layer.animation(forKey: $0) }
        if !animated.isEmpty, let shown = layer.presentation() {
          for key in Set(animated.flatMap(properties)) {
            held.append((layer, key, layer.value(forKey: key)))
            layer.setValue(shown.value(forKey: key), forKey: key)
          }
        }
        for child in layer.sublayers ?? [] { visit(child) }
        if let mask = layer.mask { visit(mask) }
      }
      func quietly(_ change: () -> Void) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        change()
        CATransaction.commit()
      }
      quietly { visit(root) }
      return { quietly { for (layer, key, value) in held { layer.setValue(value, forKey: key) } } }
    }

    // MARK: What is written

    private struct Frame {
      let atSeconds: Double
      let image: CGImage
    }

    private func frame(of taken: WindowScreenshot, atSeconds: Double) throws -> Frame {
      let scale = Double(taken.widthPx) / taken.widthPoints
      guard let source = CGImageSourceCreateWithData(taken.png as CFData, nil),
        let whole = CGImageSourceCreateImageAtIndex(source, 0, nil),
        let area = whole.cropping(
          to: areaPt.applying(.init(scaleX: scale, y: scale)).integral)
      else { throw WindowScreenshotRefusal(reason: "a frame could not be cut to its area") }
      return Frame(atSeconds: atSeconds, image: area)
    }

    private static let stripWidthPx = 2000
    private static let stripTiles = 12
    private static let captionPx = 28

    /// Up to twelve of the frames in one picture, evenly spread and each under its time.
    private func writeStrip(_ frames: [Frame], to file: URL) throws {
      let shown = min(Self.stripTiles, frames.count)
      let picked = (0..<shown).map { frames[$0 * frames.count / shown] }
      let gap = 8
      let width = min(picked[0].image.width, Self.stripWidthPx - 2 * gap)
      let height = picked[0].image.height * width / picked[0].image.width
      let columns = max(1, min(shown, (Self.stripWidthPx - gap) / (width + gap)))
      let rows = (shown + columns - 1) / columns
      let size = CGSize(
        width: gap + columns * (width + gap),
        height: gap + rows * (height + Self.captionPx + gap))
      guard let context = Self.context(size) else {
        throw WindowScreenshotRefusal(reason: "no picture could be made for the strip")
      }
      context.setFillColor(gray: 0.2, alpha: 1)
      context.fill(CGRect(origin: .zero, size: size))
      NSGraphicsContext.saveGraphicsState()
      defer { NSGraphicsContext.restoreGraphicsState() }
      NSGraphicsContext.current = NSGraphicsContext(cgContext: context, flipped: false)
      for (index, frame) in picked.enumerated() {
        let x = gap + index % columns * (width + gap)
        let top = Int(size.height) - gap - index / columns * (height + Self.captionPx + gap)
        NSAttributedString(
          string: String(format: "%.2f s", frame.atSeconds),
          attributes: [
            .font: NSFont.monospacedDigitSystemFont(ofSize: 18, weight: .medium),
            .foregroundColor: NSColor.white,
          ]
        ).draw(at: NSPoint(x: x, y: top - Self.captionPx + 3))
        context.draw(
          frame.image,
          in: CGRect(x: x, y: top - Self.captionPx - height, width: width, height: height))
      }
      guard let strip = context.makeImage() else {
        throw WindowScreenshotRefusal(reason: "the strip had no pixels")
      }
      try Self.write([strip], as: .png, to: file)
    }

    private func writeGIF(_ frames: [Frame], secondsEach: Double, to file: URL) throws {
      try Self.write(
        frames.map(\.image), as: .gif, to: file,
        whole: [kCGImagePropertyGIFDictionary: [kCGImagePropertyGIFLoopCount: 0]],
        each: [kCGImagePropertyGIFDictionary: [kCGImagePropertyGIFDelayTime: secondsEach]])
    }

    private static func write(
      _ images: [CGImage], as type: UTType, to file: URL, whole: [CFString: Any] = [:],
      each: [CFString: Any] = [:]
    ) throws {
      let made = CGImageDestinationCreateWithURL(
        file as CFURL, type.identifier as CFString, images.count, nil)
      guard let made else {
        throw WindowScreenshotRefusal(reason: "\(file.path) could not be written")
      }
      CGImageDestinationSetProperties(made, whole as CFDictionary)
      for image in images { CGImageDestinationAddImage(made, image, each as CFDictionary) }
      guard CGImageDestinationFinalize(made) else {
        throw WindowScreenshotRefusal(reason: "\(file.path) could not be written")
      }
    }

    private static func context(_ size: CGSize) -> CGContext? {
      CGContext(
        data: nil, width: Int(size.width), height: Int(size.height), bitsPerComponent: 8,
        bytesPerRow: 0,
        space: CGColorSpace(name: CGColorSpace.sRGB) ?? CGColorSpaceCreateDeviceRGB(),
        bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)
    }

    /// The mean luminance of a picture, from 0 to 1.
    private static func brightness(_ image: CGImage) -> Double {
      let size = CGSize(width: 160, height: 100)
      guard let context = context(size), let data = context.data else { return 0 }
      context.interpolationQuality = .medium
      context.draw(image, in: CGRect(origin: .zero, size: size))
      let bytes = data.assumingMemoryBound(to: UInt8.self)
      var total = 0.0
      for y in 0..<context.height {
        for x in 0..<context.width {
          let pixel = bytes + y * context.bytesPerRow + x * 4
          total +=
            RGB(
              red: Double(pixel[0]) / 255, green: Double(pixel[1]) / 255,
              blue: Double(pixel[2]) / 255
            ).luminance
        }
      }
      return total / Double(context.width * context.height)
    }
  }
#endif
