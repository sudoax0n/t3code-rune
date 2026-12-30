// A short-lived helper so the desktop app can still run on older versions of macOS.
import AVFoundation
import Foundation
import Speech

@main
struct AppleSpeech {
    static func main() async {
        guard #available(macOS 26, *), SpeechTranscriber.isAvailable else { exit(3) }
        let arguments = CommandLine.arguments
        guard arguments.count == 2 else { exit(1) }
        alarm(arguments[1] == "locales" ? 15 : 1800)
        do {
            if arguments[1] == "locales" {
                let locales = await SpeechTranscriber.supportedLocales.map { $0.identifier(.bcp47) }
                print(locales.sorted().joined(separator: ","))
            } else {
                let wav = FileHandle.standardInput.readDataToEndOfFile()
                let text = try await transcribe(wav, language: arguments[1])
                print(text)
            }
        } catch {
            exit(1)
        }
    }

    @available(macOS 26, *)
    static func transcribe(_ wav: Data, language: String) async throws -> String {
        let preferences = language == "auto" ? Locale.preferredLanguages : [language]
        var selected: Locale?
        for identifier in preferences {
            if let locale = await SpeechTranscriber.supportedLocale(equivalentTo: Locale(identifier: identifier)) {
                selected = locale
                break
            }
        }
        guard let locale = selected else { exit(2) }
        let speech = SpeechTranscriber(locale: locale, preset: .transcription)
        do {
            if let request = try await AssetInventory.assetInstallationRequest(supporting: [speech]) {
                try await request.downloadAndInstall()
            }
        } catch {
            exit(4)
        }

        // AVAudioFile needs a path only while opening the recording.
        let path = FileManager.default.temporaryDirectory.appendingPathComponent(UUID().uuidString + ".wav")
        try wav.write(to: path, options: .withoutOverwriting)
        let file: AVAudioFile
        do {
            defer { try? FileManager.default.removeItem(at: path) }
            file = try AVAudioFile(forReading: path)
        }

        let analyzer = SpeechAnalyzer(modules: [speech])
        let transcript = Task {
            var parts = [String]()
            for try await result in speech.results where result.isFinal {
                let text = String(result.text.characters).trimmingCharacters(in: .whitespacesAndNewlines)
                if !text.isEmpty { parts.append(text) }
            }
            return parts.joined(separator: " ")
        }
        do {
            if let end = try await analyzer.analyzeSequence(from: file) {
                try await analyzer.finalizeAndFinish(through: end)
            } else {
                await analyzer.cancelAndFinishNow()
            }
            return try await transcript.value
        } catch {
            transcript.cancel()
            await analyzer.cancelAndFinishNow()
            throw error
        }
    }
}
