import Foundation
import AVFoundation
import Accelerate
import CoreAudio
import CoreGraphics

// MARK: - Devices

enum AudioDevices {
    static func inputs() -> [String] {
        AVCaptureDevice.DiscoverySession(deviceTypes: [.microphone, .external], mediaType: .audio, position: .unspecified)
            .devices.map(\.localizedName)
    }

    /// The name of the Mac's default output (where system sounds play).
    static func defaultOutputName() -> String? {
        var addr = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDefaultOutputDevice,
                                              mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var id = AudioDeviceID(0)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &id) == noErr else { return nil }
        return outputs().first { $0.id == id }?.name
    }

    /// Core Audio devices with output channels.
    static func outputs() -> [(id: AudioDeviceID, name: String)] {
        var addr = AudioObjectPropertyAddress(mSelector: kAudioHardwarePropertyDevices,
                                              mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
        var size: UInt32 = 0
        guard AudioObjectGetPropertyDataSize(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size) == noErr else { return [] }
        var ids = [AudioDeviceID](repeating: 0, count: Int(size) / MemoryLayout<AudioDeviceID>.size)
        guard AudioObjectGetPropertyData(AudioObjectID(kAudioObjectSystemObject), &addr, 0, nil, &size, &ids) == noErr else { return [] }
        return ids.compactMap { id in
            var streams = AudioObjectPropertyAddress(mSelector: kAudioDevicePropertyStreams,
                                                     mScope: kAudioDevicePropertyScopeOutput, mElement: kAudioObjectPropertyElementMain)
            var ssize: UInt32 = 0
            guard AudioObjectGetPropertyDataSize(id, &streams, 0, nil, &ssize) == noErr, ssize > 0 else { return nil }
            var nameAddr = AudioObjectPropertyAddress(mSelector: kAudioObjectPropertyName,
                                                      mScope: kAudioObjectPropertyScopeGlobal, mElement: kAudioObjectPropertyElementMain)
            var name: Unmanaged<CFString>?
            var nsize = UInt32(MemoryLayout<Unmanaged<CFString>?>.size)
            guard AudioObjectGetPropertyData(id, &nameAddr, 0, nil, &nsize, &name) == noErr, let n = name else { return nil }
            return (id, n.takeRetainedValue() as String)
        }
    }
}

// MARK: - Receive

/// Reads the rig's audio (read-only: macOS lets several apps share an input, so WSJT-X keeps
/// working), converts it to 12 kHz mono, and keeps the last 90 s indexed by UTC time so each
/// period can be cut out exactly. Also draws the waterfall.
final class RxAudio: NSObject, ObservableObject, AVCaptureAudioDataOutputSampleBufferDelegate {
    enum State: Equatable { case off, asking, denied, noDevice(String), running(String), failed(String) }

    static let rate = 12_000.0
    private static let ringSize = 12_000 * 90

    // Waterfall: 5 Hz columns to 3 kHz, 2 rows a second, 2 minutes.
    static let maxHz = 3000.0
    static let colHz = 5.0
    static let columns = Int(maxHz / colHz)
    static let rows = 240
    private static let rowSamples = 6_000
    private static let fftLog2: vDSP_Length = 12               // 4096 samples, 0.34 s
    private static let palette = makePalette()

    @Published private(set) var state: State = .off
    @Published private(set) var waterfall: CGImage?
    @Published private(set) var spectrum: [Float] = []        // dB above the noise floor, per column
    @Published private(set) var rowTimes: [Date] = []         // newest first
    @Published private(set) var rowBands: [String] = []
    @Published private(set) var levelDB: Float = -99          // input level, dBFS RMS

    /// Band name stamped on waterfall rows (set from the main thread).
    var band: String { get { lock.lock(); defer { lock.unlock() }; return _band } set { lock.lock(); _band = newValue; lock.unlock() } }
    private var _band = ""

    private var session: AVCaptureSession?
    private let queue = DispatchQueue(label: "qsostudio.rx", qos: .userInteractive)
    /// Starts and stops sessions: not on `queue`, where stopping a session from its own delivery
    /// queue risks a deadlock, and a dead device's slow stop would hold up the audio.
    private let sessionQueue = DispatchQueue(label: "qsostudio.rx-session", qos: .userInitiated)
    /// When audio last arrived, and when the input was (re)opened (uptime seconds). Guarded by `lock`.
    private var lastAudio: TimeInterval = 0
    private var openedAt: TimeInterval = 0

    /// How long the open input has gone without delivering any audio. A capture session doesn't
    /// notice its device going away (radio power-cycled, USB reset, the Mac waking): it just stops.
    var silentFor: TimeInterval {
        lock.lock(); defer { lock.unlock() }
        guard openedAt > 0 else { return 0 }
        return ProcessInfo.processInfo.systemUptime - max(lastAudio, openedAt)
    }
    private let lock = NSLock()

    // Audio queue state.
    private var channel = 0
    private var converter: AVAudioConverter?
    private var inFormat: AVAudioFormat?
    private let outFormat = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: RxAudio.rate, channels: 1, interleaved: false)!
    private var ring = [Float](repeating: 0, count: RxAudio.ringSize)
    private var writePos: Int64 = -1                             // absolute index (UTC seconds * 12000) of the next sample
    /// The first sample written since the audio (re)started or jumped: anything older in the ring
    /// is from before a gap, possibly 90 s old (the ring's length), and must read as silence.
    private var validFrom: Int64 = .max
    private var sinceRow = 0
    private var fft: FFTSetup?
    private var window = [Float]()
    private var pixels = [UInt32](repeating: RxAudio.palette[0], count: RxAudio.columns * RxAudio.rows)
    private var times: [Date] = []
    private var bands: [String] = []
    private var recent: [[Float]] = []
    private var levelAcc: Float = 0
    // For the web page: the newest rows as palette indexes (0-255, one byte a column), numbered so
    // a page can ask for only what it hasn't got. Guarded by `lock`.
    private var webSeq = 0
    private var webRows: [(seq: Int, time: Double, band: String, px: Data)] = []
    private var webSpectrum = Data()
    private var levelN = 0

    // MARK: Start / stop

    func start(device: String, rightChannel: Bool) {
        switch AVCaptureDevice.authorizationStatus(for: .audio) {
        case .authorized:
            open(device: device, rightChannel: rightChannel)
        case .notDetermined:
            state = .asking
            AVCaptureDevice.requestAccess(for: .audio) { ok in
                DispatchQueue.main.async {
                    if ok { self.open(device: device, rightChannel: rightChannel) } else { self.state = .denied }
                }
            }
        default:
            state = .denied
        }
    }

    func stop() {
        let s = session
        session = nil
        sessionQueue.async { s?.stopRunning() }
        state = .off
    }

    private func open(device: String, rightChannel: Bool) {
        let old = session
        session = nil
        sessionQueue.async { old?.stopRunning() }
        let devs = AVCaptureDevice.DiscoverySession(deviceTypes: [.microphone, .external], mediaType: .audio, position: .unspecified).devices
        guard let dev = devs.first(where: { $0.localizedName == device }) ?? (device.isEmpty ? devs.first : nil) else {
            state = .noDevice(device)
            return
        }
        let s = AVCaptureSession()
        do {
            let input = try AVCaptureDeviceInput(device: dev)
            guard s.canAddInput(input) else { throw NSError(domain: "audio", code: 1) }
            s.addInput(input)
            let out = AVCaptureAudioDataOutput()
            out.audioSettings = [AVFormatIDKey: kAudioFormatLinearPCM, AVLinearPCMIsFloatKey: true,
                                 AVLinearPCMBitDepthKey: 32, AVLinearPCMIsNonInterleaved: false,
                                 AVLinearPCMIsBigEndianKey: false]
            out.setSampleBufferDelegate(self, queue: queue)
            guard s.canAddOutput(out) else { throw NSError(domain: "audio", code: 2) }
            s.addOutput(out)
        } catch {
            state = .failed("Couldn't open \(dev.localizedName)")
            return
        }
        session = s
        state = .running(dev.localizedName)
        lock.lock(); openedAt = ProcessInfo.processInfo.systemUptime; lock.unlock()
        sessionQueue.async {
            // After the old session's last buffer (already queued on `queue`), before the new one's first.
            self.queue.sync {
                self.channel = rightChannel ? 1 : 0
                self.converter = nil
                self.lock.lock(); self.writePos = -1; self.lock.unlock()   // read by samples() on other threads
            }
            s.startRunning()
        }
    }

    // MARK: Reading periods

    /// 12 kHz samples starting at UTC time `t` (seconds since 1970). Missing audio is silence.
    func samples(from t: TimeInterval, count: Int) -> [Float] {
        let start = Int64((t * Self.rate).rounded())
        var out = [Float](repeating: 0, count: max(0, count))
        lock.lock(); defer { lock.unlock() }
        guard writePos > 0 else { return out }
        // The part the ring still holds, copied in at most two runs (the capture queue waits on
        // this lock: no per-sample work for 13.9 s of audio).
        let size = Int64(Self.ringSize)
        let lo = max(start, writePos - size, validFrom), hi = min(start + Int64(out.count), writePos)
        guard lo < hi else { return out }
        out.withUnsafeMutableBufferPointer { o in
            ring.withUnsafeBufferPointer { r in
                var i = lo
                while i < hi {
                    let p = Int(i % size), run = Int(min(hi - i, size - Int64(p)))
                    (o.baseAddress! + Int(i - start)).update(from: r.baseAddress! + p, count: run)
                    i += Int64(run)
                }
            }
        }
        return out
    }

    /// UTC time of the newest sample, or 0 before any audio.
    var newestTime: TimeInterval {
        lock.lock(); defer { lock.unlock() }
        return writePos > 0 ? Double(writePos) / Self.rate : 0
    }

    // MARK: Capture (audio queue)

    func captureOutput(_ output: AVCaptureOutput, didOutput sb: CMSampleBuffer, from connection: AVCaptureConnection) {
        guard let fd = CMSampleBufferGetFormatDescription(sb),
              let asbd = CMAudioFormatDescriptionGetStreamBasicDescription(fd)?.pointee,
              asbd.mFormatFlags & kAudioFormatFlagIsFloat != 0 else { return }
        let chans = Int(asbd.mChannelsPerFrame)
        guard chans > 0, asbd.mBitsPerChannel == 32 else { return }
        let ch = min(channel, chans - 1)
        var block: CMBlockBuffer?
        var abl = AudioBufferList()
        let st = CMSampleBufferGetAudioBufferListWithRetainedBlockBuffer(
            sb, bufferListSizeNeededOut: nil, bufferListOut: &abl, bufferListSize: MemoryLayout<AudioBufferList>.size,
            blockBufferAllocator: nil, blockBufferMemoryAllocator: nil, flags: 0, blockBufferOut: &block)
        guard st == noErr, let data = abl.mBuffers.mData else { return }
        let frames = Int(abl.mBuffers.mDataByteSize) / (4 * chans)
        guard frames > 0 else { return }

        // When the first sample was captured, in UTC.
        let pts = CMSampleBufferGetPresentationTimeStamp(sb)
        let hostNow = CMClockGetTime(CMClockGetHostTimeClock())
        let firstUTC = Date().timeIntervalSince1970 - (hostNow.seconds - pts.seconds)

        if converter == nil || inFormat?.sampleRate != asbd.mSampleRate {
            inFormat = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: asbd.mSampleRate, channels: 1, interleaved: false)
            converter = inFormat.flatMap { AVAudioConverter(from: $0, to: outFormat) }
            converter?.primeMethod = .none
            lock.lock(); writePos = -1; lock.unlock()
        }
        guard let converter, let inFormat,
              let inBuf = AVAudioPCMBuffer(pcmFormat: inFormat, frameCapacity: AVAudioFrameCount(frames)) else { return }
        inBuf.frameLength = AVAudioFrameCount(frames)
        let src = data.assumingMemoryBound(to: Float.self)
        let dst = inBuf.floatChannelData![0]
        for i in 0..<frames { dst[i] = src[i * chans + ch] }

        let cap = AVAudioFrameCount(Double(frames) * Self.rate / asbd.mSampleRate + 32)
        guard let outBuf = AVAudioPCMBuffer(pcmFormat: outFormat, frameCapacity: cap) else { return }
        var fed = false
        var err: NSError?
        converter.convert(to: outBuf, error: &err) { _, status in
            if fed { status.pointee = .noDataNow; return nil }
            fed = true
            status.pointee = .haveData
            return inBuf
        }
        let n = Int(outBuf.frameLength)
        guard err == nil, n > 0 else { return }
        let out = outBuf.floatChannelData![0]

        lock.lock()
        lastAudio = ProcessInfo.processInfo.systemUptime
        // Keep a continuous sample count; re-sync to the clock only if it drifts by 40 ms.
        let measured = Int64((firstUTC * Self.rate).rounded())
        if writePos < 0 {
            writePos = measured
            validFrom = measured
        } else if measured - writePos > 480 {
            // A gap (capture stalled, device restarted, sleep): what's between is silence, not
            // whatever the ring held from 90 s ago.
            if measured - writePos >= Int64(Self.ringSize) {
                validFrom = measured
            } else {
                for i in writePos..<measured { ring[Int(i % Int64(Self.ringSize))] = 0 }
            }
            writePos = measured
        } else if writePos - measured > 480 {
            writePos = measured                     // clock stepped back: rewrite from here
        }
        for i in 0..<n {
            ring[Int((writePos + Int64(i)) % Int64(Self.ringSize))] = out[i]
        }
        writePos += Int64(n)
        let bandNow = _band
        lock.unlock()

        // Level and waterfall.
        var ms: Float = 0
        vDSP_measqv(out, 1, &ms, vDSP_Length(n))
        levelAcc += ms * Float(n); levelN += n
        sinceRow += n
        if sinceRow >= Self.rowSamples {
            sinceRow = 0
            let db = 10 * log10(levelAcc / Float(max(1, levelN)) + 1e-12)
            levelAcc = 0; levelN = 0
            makeRow(band: bandNow, level: db)
        }
    }

    private func makeRow(band: String, level: Float) {
        let n = 1 << Int(Self.fftLog2), half = n / 2
        if fft == nil {
            fft = vDSP_create_fftsetup(Self.fftLog2, FFTRadix(kFFTRadix2))
            window = [Float](repeating: 0, count: n)
            vDSP_hann_window(&window, vDSP_Length(n), Int32(vDSP_HANN_NORM))
        }
        guard let fft else { return }
        lock.lock()
        let end = writePos
        var x = [Float](repeating: 0, count: n)
        for i in 0..<n { x[i] = ring[Int((end - Int64(n) + Int64(i) + Int64(Self.ringSize)) % Int64(Self.ringSize))] }
        lock.unlock()
        vDSP_vmul(x, 1, window, 1, &x, 1, vDSP_Length(n))
        var re = [Float](repeating: 0, count: half), im = [Float](repeating: 0, count: half)
        var power = [Float](repeating: 0, count: half)
        re.withUnsafeMutableBufferPointer { rp in
            im.withUnsafeMutableBufferPointer { ip in
                var split = DSPSplitComplex(realp: rp.baseAddress!, imagp: ip.baseAddress!)
                x.withUnsafeBufferPointer { xp in
                    xp.baseAddress!.withMemoryRebound(to: DSPComplex.self, capacity: half) {
                        vDSP_ctoz($0, 2, &split, 1, vDSP_Length(half))
                    }
                }
                vDSP_fft_zrip(fft, &split, 1, Self.fftLog2, FFTDirection(FFT_FORWARD))
                vDSP_zvmags(&split, 1, &power, 1, vDSP_Length(half))
            }
        }
        let binHz = Self.rate / Double(n)
        var cols = [Float](repeating: 0, count: Self.columns)
        for c in 0..<Self.columns {
            let lo = Int(Double(c) * Self.colHz / binHz), hi = max(lo, Int(Double(c + 1) * Self.colHz / binHz) - 1)
            var m: Float = 0
            for b in lo...min(hi, half - 1) { m = max(m, power[b]) }
            cols[c] = 10 * log10(m + 1e-20)
        }
        let floor = cols[40..<560].sorted()[260]                    // median over 200–2800 Hz
        let rel = cols.map { $0 - floor }

        let w = Self.columns
        var idx = [UInt8](repeating: 0, count: w)
        pixels.withUnsafeMutableBufferPointer { px in
            let base = px.baseAddress!
            memmove(base + w, base, (Self.rows - 1) * w * 4)
            for c in 0..<w {
                let t = (rel[c] + 8) / 36
                idx[c] = UInt8(max(0, min(1, t)) * 255)
                px[c] = Self.palette[Int(idx[c])]
            }
        }
        times.insert(Date(), at: 0)
        bands.insert(band, at: 0)
        if times.count > Self.rows { times.removeLast(); bands.removeLast() }
        recent.append(rel)
        if recent.count > 4 { recent.removeFirst() }
        var avg = [Float](repeating: 0, count: w)
        for r in recent { vDSP_vadd(avg, 1, r, 1, &avg, 1, vDSP_Length(w)) }
        var k = 1 / Float(recent.count)
        vDSP_vsmul(avg, 1, &k, &avg, 1, vDSP_Length(w))

        // Spectrum for the web page: dB above the floor, -6...+34 as 0...200.
        let specBytes = Data(avg.map { UInt8(max(0, min(200, (($0 + 6) * 5).rounded()))) })
        lock.lock()
        webSeq += 1
        webRows.append((webSeq, Date().timeIntervalSince1970, band, Data(idx)))
        if webRows.count > Self.rows { webRows.removeFirst(webRows.count - Self.rows) }
        webSpectrum = specBytes
        lock.unlock()

        // At most one update waiting for the main thread, carrying the newest row: queued one per
        // row, a busy main thread let them (a 576 KB image each) pile up by the gigabyte.
        lock.lock()
        let first = uiUpdate == nil
        uiUpdate = UIUpdate(image: Self.image(pixels), spectrum: avg, times: times, bands: bands, level: level)
        lock.unlock()
        if first { DispatchQueue.main.async { self.showUpdate() } }
    }

    private struct UIUpdate { let image: CGImage?; let spectrum: [Float]; let times: [Date]; let bands: [String]; let level: Float }
    private var uiUpdate: UIUpdate?                              // guarded by `lock`

    private func showUpdate() {
        lock.lock(); let u = uiUpdate; uiUpdate = nil; lock.unlock()
        guard let u else { return }
        waterfall = u.image
        spectrum = u.spectrum
        rowTimes = u.times
        rowBands = u.bands
        levelDB = u.level
    }

    /// Waterfall rows newer than `since` (all of them, up to 2 minutes, for a new page), oldest
    /// first, and the current spectrum; for the web page. Any thread.
    /// The top of the radio's receive passband on `band`: the highest frequency where the noise
    /// floor (median over the last minute or so of waterfall lines) is within 6 dB of the
    /// band's middle. Signals are rare enough not to move a median. Nil until there are enough lines.
    func passbandTopHz(band: String) -> Int? {
        lock.lock()
        let rows = webRows.suffix(120).filter { $0.band == band }.map(\.px)
        lock.unlock()
        guard rows.count >= 40 else { return nil }
        // Waterfall levels are (dB over the floor + 8) / 36 * 255: -6 dB is about 14.
        let group = 4                                           // 20 Hz
        var c = Self.columns - group
        while c >= 0 {
            var v = [UInt8](); v.reserveCapacity(rows.count * group)
            for r in rows where r.count >= c + group { v.append(contentsOf: r[c..<(c + group)]) }
            v.sort()
            if !v.isEmpty, v[v.count / 2] >= 14 { return Int(Double(c + group / 2) * Self.colHz) }
            c -= group
        }
        return nil
    }

    func webWaterfall(since: Int) -> [String: Any] {
        // Copy under the lock, encode outside it: the capture queue waits on this lock.
        lock.lock()
        let rows = webRows.filter { $0.seq > since }, seq = webSeq, spectrum = webSpectrum
        lock.unlock()
        return ["seq": seq, "columns": Self.columns, "maxHz": Self.maxHz, "rowsMax": Self.rows,
                "rows": rows.map { ["seq": $0.seq, "t": $0.time, "band": $0.band, "px": $0.px.base64EncodedString()] },
                "spectrum": spectrum.base64EncodedString()]
    }

    private static func image(_ px: [UInt32]) -> CGImage? {
        let data = px.withUnsafeBufferPointer { Data(buffer: $0) } as CFData
        guard let provider = CGDataProvider(data: data) else { return nil }
        return CGImage(width: columns, height: rows, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: columns * 4,
                       space: CGColorSpaceCreateDeviceRGB(),
                       bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.noneSkipLast.rawValue),
                       provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    }

    /// WSJT-X-like palette: dark navy noise, blue, then yellow and red for strong signals.
    private static func makePalette() -> [UInt32] {
        let stops: [(Double, (Double, Double, Double))] = [
            (0.00, (0.00, 0.00, 0.10)), (0.22, (0.02, 0.10, 0.62)), (0.42, (0.10, 0.30, 1.00)),
            (0.58, (0.85, 0.88, 0.20)), (0.78, (1.00, 0.70, 0.00)), (1.00, (1.00, 0.15, 0.00)),
        ]
        return (0..<256).map { i in
            let t = Double(i) / 255
            let j = stops.lastIndex { $0.0 <= t } ?? 0
            let a = stops[j], b = stops[min(j + 1, stops.count - 1)]
            let f = b.0 > a.0 ? (t - a.0) / (b.0 - a.0) : 0
            func ch(_ x: Double, _ y: Double) -> UInt32 { UInt32(max(0, min(255, (x + (y - x) * f) * 255))) }
            return (ch(a.1.0, b.1.0) << 0) | (ch(a.1.1, b.1.1) << 8) | (ch(a.1.2, b.1.2) << 16) | (255 << 24)
        }
    }
}

// MARK: - Transmit

/// Plays transmit audio to the rig's input (the USB codec) at an exact UTC time. Opened only for
/// transmitting with the radio connected; nothing plays otherwise.
final class TxAudio {
    private var engine: AVAudioEngine?
    private var player: AVAudioPlayerNode?
    private(set) var deviceName = ""
    private(set) var sampleRate = 48_000.0
    private var format: AVAudioFormat?
    private var deviceID = AudioDeviceID(0)
    private var stale = false                       // the engine reconfigured itself since it was opened
    private var changeObserver: NSObjectProtocol?

    /// Open, running, and still playing to the device it was opened on. macOS can move an
    /// AVAudioEngine to a new default output when one appears (AirPods connecting, say): the radio
    /// would then be keyed with its audio going to the headphones. Checked before every
    /// transmission; when it's false, the device is opened again.
    var isOpen: Bool {
        guard !stale, let e = engine, e.isRunning else { return false }
        return currentDevice == deviceID
    }

    /// The device the engine is actually playing to now.
    private var currentDevice: AudioDeviceID? {
        guard let unit = engine?.outputNode.audioUnit else { return nil }
        var cur = AudioDeviceID(0)
        var size = UInt32(MemoryLayout<AudioDeviceID>.size)
        guard AudioUnitGetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0, &cur, &size) == noErr
        else { return nil }
        return cur
    }

    /// Where the audio went, when it's no longer on the device it was opened on (for the log).
    var strayDeviceName: String? {
        guard engine != nil, let cur = currentDevice, cur != deviceID else { return nil }
        return AudioDevices.outputs().first { $0.id == cur }?.name
    }

    /// Opens the output device by name. Returns an error message, or nil.
    func open(device: String) -> String? {
        close()
        guard let dev = AudioDevices.outputs().first(where: { $0.name == device }) else {
            return "Audio output “\(device)” isn't connected"
        }
        let e = AVAudioEngine()
        guard let unit = e.outputNode.audioUnit else { return "Can't use the audio output" }
        var id = dev.id
        let st = AudioUnitSetProperty(unit, kAudioOutputUnitProperty_CurrentDevice, kAudioUnitScope_Global, 0,
                                      &id, UInt32(MemoryLayout<AudioDeviceID>.size))
        guard st == noErr else { return "Can't select “\(device)” for output" }
        let hw = e.outputNode.outputFormat(forBus: 0)
        guard hw.sampleRate > 0 else { return "“\(device)” has no output format" }
        let fmt = AVAudioFormat(commonFormat: .pcmFormatFloat32, sampleRate: hw.sampleRate, channels: 1, interleaved: false)!
        let p = AVAudioPlayerNode()
        e.attach(p)
        e.connect(p, to: e.mainMixerNode, format: fmt)
        e.mainMixerNode.outputVolume = 1
        do { try e.start() } catch { return "Couldn't start audio output: \(error.localizedDescription)" }
        engine = e; player = p; format = fmt; sampleRate = hw.sampleRate; deviceName = device
        deviceID = dev.id; stale = false
        // macOS posts a configuration change right after the start whenever the radio's output
        // isn't the Mac's default output (AirPods connected, say), with nothing actually wrong.
        // Only a real change counts: the engine stopped, or moved to another device.
        changeObserver = NotificationCenter.default.addObserver(forName: .AVAudioEngineConfigurationChange, object: e, queue: .main) {
            [weak self] _ in self?.configurationChanged()
        }
        return nil
    }

    private func configurationChanged() {
        guard let e = engine else { return }
        guard currentDevice == deviceID else { stale = true; return }      // moved: open it again
        if !e.isRunning {
            do { try e.start() } catch { stale = true }                    // stopped: start it again
        }
    }

    func close() {
        if let changeObserver { NotificationCenter.default.removeObserver(changeObserver) }
        changeObserver = nil
        player?.stop()
        engine?.stop()
        engine = nil; player = nil; format = nil; deviceName = ""; deviceID = 0; stale = false
    }

    /// Plays `samples` (at `sampleRate`) starting at UTC time `t`, scaled by `gain`.
    func play(_ samples: [Float], at t: TimeInterval, gain: Float) -> Bool {
        guard let player, let format, isOpen,
              let buf = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(samples.count)) else { return false }
        buf.frameLength = AVAudioFrameCount(samples.count)
        var g = max(0, min(1, gain))
        samples.withUnsafeBufferPointer { vDSP_vsmul($0.baseAddress!, 1, &g, buf.floatChannelData![0], 1, vDSP_Length(samples.count)) }
        player.stop()
        player.scheduleBuffer(buf, at: nil, options: [])
        let delay = max(0, t - Date().timeIntervalSince1970)
        let host = mach_absolute_time() + AVAudioTime.hostTime(forSeconds: delay)
        player.play(at: AVAudioTime(hostTime: host))
        return true
    }

    func stop() { player?.stop() }
}
