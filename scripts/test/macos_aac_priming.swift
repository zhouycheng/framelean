// Compare native decoded PCM on the presentation timeline, independent of FFmpeg.
import AVFoundation
import CryptoKit
import Foundation

struct AudioResult: Equatable {
    var samples = 0
    var first = CMTime.invalid
    var end = CMTime.invalid
    var digest = ""
}

func readAudio(_ path: String) async throws -> AudioResult {
    let url = URL(fileURLWithPath: path)
    let asset = AVURLAsset(url: url, options: [AVURLAssetPreferPreciseDurationAndTimingKey: true])
    guard let track = try await asset.loadTracks(withMediaType: .audio).first else {
        throw CocoaError(.fileReadCorruptFile)
    }
    let reader = try AVAssetReader(asset: asset)
    let output = AVAssetReaderTrackOutput(track: track, outputSettings: [
        AVFormatIDKey: kAudioFormatLinearPCM, AVLinearPCMBitDepthKey: 16,
        AVLinearPCMIsFloatKey: false, AVLinearPCMIsBigEndianKey: false,
        AVLinearPCMIsNonInterleaved: false
    ])
    output.alwaysCopiesSampleData = false
    reader.add(output)
    guard reader.startReading() else { throw reader.error ?? CocoaError(.fileReadCorruptFile) }
    var result = AudioResult()
    var hash = SHA256()
    while try autoreleasepool(invoking: { () throws -> Bool in
        guard let sample = output.copyNextSampleBuffer() else { return false }
        guard let block = CMSampleBufferGetDataBuffer(sample) else { throw CocoaError(.fileReadCorruptFile) }
        let length = CMBlockBufferGetDataLength(block)
        var bytes = Data(count: length)
        let status = bytes.withUnsafeMutableBytes {
            CMBlockBufferCopyDataBytes(block, atOffset: 0, dataLength: length, destination: $0.baseAddress!)
        }
        guard status == noErr else { throw CocoaError(.fileReadCorruptFile) }
        hash.update(data: bytes)
        let start = CMSampleBufferGetPresentationTimeStamp(sample)
        if !result.first.isValid { result.first = start }
        result.end = CMTimeAdd(start, CMSampleBufferGetDuration(sample))
        result.samples += CMSampleBufferGetNumSamples(sample)
        return true
    }) {}
    guard reader.status == .completed, result.samples > 0 else {
        throw reader.error ?? CocoaError(.fileReadCorruptFile)
    }
    result.digest = hash.finalize().map { String(format: "%02x", $0) }.joined()
    return result
}

guard CommandLine.arguments.count == 3 else { exit(2) }
let input = try await readAudio(CommandLine.arguments[1])
let output = try await readAudio(CommandLine.arguments[2])
guard input == output else {
    FileHandle.standardError.write(Data("PCM differs: \(input) / \(output)\n".utf8))
    exit(1)
}
print("\(input.samples) samples per channel, SHA-256 \(input.digest)")
