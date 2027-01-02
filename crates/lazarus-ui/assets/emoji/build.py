#!/usr/bin/env python3
"""Builds `index.tsv` and the two empty fonts from the official sources.

    python3 -I build.py Noto-COLRv1.ttf emoji-test.txt annotations/en.xml annotationsDerived/en.xml [annotations/fr.xml annotationsDerived/fr.xml]

Sources: googlefonts/noto-emoji v2026-09-24-unicode18_0 (2D/fonts), unicode.org/Public/emoji/latest,
unicode-org/cldr release-49-1 (common/). Only run it again to change the version of Unicode.
Names come from the first two annotation files; the names and search words of the next ones only serve the search.
"""
import re, sys
import xml.etree.ElementTree as ET
from pathlib import Path
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

HERE = Path(__file__).parent
CATEGORIES = {
    "Smileys & Emotion": 0, "People & Body": 1, "Animals & Nature": 2, "Food & Drink": 3, "Activities": 4,
    "Travel & Places": 5, "Objects": 6, "Symbols": 7, "Flags": 8,
}
TONES = range(0x1F3FB, 0x1F400)


def glyphs(font):
    """Sequence of characters -> glyphs, through the ligatures of the font (`ccmp`)."""
    cmap = font.getBestCmap()
    lig = font["GSUB"].table.LookupList.Lookup[0].SubTable[0].ligatures

    def shape(sequence):
        g, out, i = [cmap[ord(c)] for c in sequence], [], 0
        while i < len(g):
            for l in sorted(lig.get(g[i], []), key=lambda l: -len(l.Component)):
                if g[i + 1 : i + 1 + len(l.Component)] == l.Component:
                    out.append(l.LigGlyph)
                    i += 1 + len(l.Component)
                    break
            else:
                out.append(g[i])
                i += 1
        return out

    return shape


def annotations(*files):
    names, words = {}, {}
    for n, f in enumerate(files):
        for a in ET.parse(f).iter("annotation"):
            key = a.get("cp").replace("\ufe0f", "")
            if a.get("type") != "tts":
                words[key] = f"{words[key]} | {a.text}" if key in words else a.text
            elif n < 2:
                names[key] = a.text
            else:
                words[key] = f"{words[key]} | {a.text}" if key in words else a.text
    return names, words


def empty_font(name, advance, characters):
    """Glyphs without a drawing, with the vertical metrics of Space Grotesk: they hold the place of an emoji."""
    fb = FontBuilder(1000, isTTF=True)
    fb.setupGlyphOrder([".notdef", "space", "empty"])
    fb.setupCharacterMap({0x20: "space", **{c: "empty" for c in characters}})
    empty = TTGlyphPen(None).glyph()
    fb.setupGlyf({g: empty for g in (".notdef", "space", "empty")})
    fb.setupHorizontalMetrics({g: (advance, 0) for g in (".notdef", "space", "empty")})
    fb.setupHorizontalHeader(ascent=984, descent=-292)
    fb.setupNameTable({"familyName": name, "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=984, sTypoDescender=-292, usWinAscent=984, usWinDescent=292, sCapHeight=700, sxHeight=489)
    fb.setupPost()
    fb.save(HERE / f"{name}.ttf")


def main(font, test, *cldr):
    font = TTFont(font)
    shape, (names, words) = glyphs(font), annotations(*cldr)
    lines, firsts, others, group = [], set(), set(), 0
    for l in Path(test).read_text().splitlines():
        if l.startswith("# group:"):
            group = CATEGORIES.get(l[8:].strip())
        if not re.search("; (fully-qualified|component) ", l):
            continue
        full = "".join(chr(int(x, 16)) for x in l.split(";")[0].split())
        sequence = full.replace("\ufe0f", "")
        g = shape(sequence)
        assert len(g) == 1, sequence
        # Skin tones are reached from the neutral emoji: they are not in the catalogue.
        toned = any(ord(c) in TONES for c in sequence)
        cat = "-" if group is None or toned else group
        name = "" if cat == "-" else names.get(sequence, "")
        keys = "" if cat == "-" else words.get(sequence, "").replace(" | ", " ")
        if cat != "-" and not name:
            print("no name:", sequence, l.split("#")[1])
            name = re.sub(r"^\S+ E[\d.]+ ", "", l.split("#", 1)[1].strip())
        lines.append(f"{full}\t{font.getGlyphID(g[0])}\t{cat}\t{name}\t{keys}")
        firsts.add(ord(sequence[0]))
        others.update(map(ord, sequence[1:]))
    (HERE / "index.tsv").write_text("\n".join(lines) + "\n")
    empty_font("emoji-place", 1330, firsts)
    empty_font("emoji-rest", 0, others | {0xFE0F})
    print(len(lines), "emojis")


main(*sys.argv[1:])
