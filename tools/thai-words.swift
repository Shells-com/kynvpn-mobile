// The Thai words of the app's Thai catalog, one a line: where a line of
// Thai may break (Thai is written without spaces between words, and the app
// breaks lines itself: app/src/ui/text.rs). Run again after changing
// app/i18n/th.txt:
//
//     swift tools/thai-words.swift app/i18n/th.txt > app/i18n/th.words
//
// The words are the system's (ICU's dictionary), so this runs on a Mac.

import Foundation

func isThai(_ s: Unicode.Scalar) -> Bool { (0x0E00...0x0E7F).contains(s.value) }

let path = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "app/i18n/th.txt"
let text = try String(contentsOfFile: path, encoding: .utf8)
var words = Set<String>()
for line in text.split(separator: "\n") {
    if line.hasPrefix("#") { continue }
    guard let eq = line.range(of: " = ") else { continue }
    let value = String(line[eq.upperBound...])
    value.enumerateSubstrings(in: value.startIndex..., options: [.byWords, .localized]) { word, _, _, _ in
        guard let word = word else { return }
        if word.unicodeScalars.allSatisfy(isThai) { words.insert(word) }
    }
}
for w in words.sorted() { print(w) }
