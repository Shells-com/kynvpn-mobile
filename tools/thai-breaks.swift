// Marks where a line may break in the app's Thai catalog. Thai is written
// without spaces between words, and Stipple breaks its lines at spaces and
// at U+200B ZERO WIDTH SPACE only (finding the words takes a dictionary):
// this puts a U+200B between every two Thai words of each text. Run again
// after changing app/i18n/th.txt (it takes out the marks that are there
// first, so it can be run any number of times):
//
//     swift tools/thai-breaks.swift app/i18n/th.txt
//
// The words are the system's (ICU's dictionary), so this runs on a Mac.

import Foundation

func isThai(_ c: Character) -> Bool {
    c.unicodeScalars.allSatisfy { (0x0E00...0x0E7F).contains($0.value) }
}

let mark: Character = "\u{200B}"
let path = CommandLine.arguments.count > 1 ? CommandLine.arguments[1] : "app/i18n/th.txt"
let text = try String(contentsOfFile: path, encoding: .utf8)
var out: [String] = []
for line in text.components(separatedBy: "\n") {
    guard !line.hasPrefix("#"), let eq = line.range(of: " = ") else {
        out.append(line)
        continue
    }
    let value = String(line[eq.upperBound...].filter { $0 != mark })
    var starts = Set<String.Index>()
    value.enumerateSubstrings(in: value.startIndex..., options: [.byWords, .localized]) { _, range, _, _ in
        starts.insert(range.lowerBound)
    }
    var marked = ""
    var index = value.startIndex
    var previous: Character? = nil
    while index < value.endIndex {
        let c = value[index]
        if starts.contains(index), let p = previous, isThai(p), isThai(c) {
            marked.append(mark)
        }
        marked.append(c)
        previous = c
        index = value.index(after: index)
    }
    out.append(String(line[..<eq.upperBound]) + marked)
}
try out.joined(separator: "\n").write(toFile: path, atomically: true, encoding: .utf8)
