#!/usr/bin/env python3
"""Fabrique `index.tsv` et les deux polices vides à partir des sources officielles.

    python3 -I fabriquer.py Noto-COLRv1.ttf emoji-test.txt annotations/fr.xml annotationsDerived/fr.xml

Sources : googlefonts/noto-emoji v2026-09-24-unicode18_0 (2D/fonts), unicode.org/Public/emoji/latest,
unicode-org/cldr release-49-1 (common/). À relancer seulement pour changer de version d'Unicode.
"""
import re, sys
import xml.etree.ElementTree as ET
from pathlib import Path
from fontTools.fontBuilder import FontBuilder
from fontTools.pens.ttGlyphPen import TTGlyphPen
from fontTools.ttLib import TTFont

ICI = Path(__file__).parent
CATEGORIES = {
    "Smileys & Emotion": 0, "People & Body": 1, "Animals & Nature": 2, "Food & Drink": 3, "Activities": 4,
    "Travel & Places": 5, "Objects": 6, "Symbols": 7, "Flags": 8,
}
TEINTES = range(0x1F3FB, 0x1F400)


def glyphes(police):
    """Suite de caractères -> glyphes, par les ligatures de la police (`ccmp`)."""
    cmap = police.getBestCmap()
    lig = police["GSUB"].table.LookupList.Lookup[0].SubTable[0].ligatures

    def forme(suite):
        g, out, i = [cmap[ord(c)] for c in suite], [], 0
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

    return forme


def annotations(*fichiers):
    noms, mots = {}, {}
    for f in fichiers:
        for a in ET.parse(f).iter("annotation"):
            (noms if a.get("type") == "tts" else mots)[a.get("cp").replace("\ufe0f", "")] = a.text
    return noms, mots


def police_vide(nom, avance, caracteres):
    """Glyphes sans dessin, aux mesures verticales de Space Grotesk : ils tiennent la place d'un emoji."""
    fb = FontBuilder(1000, isTTF=True)
    fb.setupGlyphOrder([".notdef", "space", "vide"])
    fb.setupCharacterMap({0x20: "space", **{c: "vide" for c in caracteres}})
    vide = TTGlyphPen(None).glyph()
    fb.setupGlyf({g: vide for g in (".notdef", "space", "vide")})
    fb.setupHorizontalMetrics({g: (avance, 0) for g in (".notdef", "space", "vide")})
    fb.setupHorizontalHeader(ascent=984, descent=-292)
    fb.setupNameTable({"familyName": nom, "styleName": "Regular"})
    fb.setupOS2(sTypoAscender=984, sTypoDescender=-292, usWinAscent=984, usWinDescent=292, sCapHeight=700, sxHeight=489)
    fb.setupPost()
    fb.save(ICI / f"{nom}.ttf")


def main(police, test, *cldr):
    police = TTFont(police)
    forme, (noms, mots) = glyphes(police), annotations(*cldr)
    lignes, premiers, suivants, groupe = [], set(), set(), 0
    for l in Path(test).read_text().splitlines():
        if l.startswith("# group:"):
            groupe = CATEGORIES.get(l[8:].strip())
        if not re.search("; (fully-qualified|component) ", l):
            continue
        complete = "".join(chr(int(x, 16)) for x in l.split(";")[0].split())
        suite = complete.replace("\ufe0f", "")
        g = forme(suite)
        assert len(g) == 1, suite
        # Les teintes de peau s'obtiennent depuis l'emoji neutre : elles ne sont pas au catalogue.
        teinte = any(ord(c) in TEINTES for c in suite)
        cat = "-" if groupe is None or teinte else groupe
        nom = "" if cat == "-" else noms.get(suite, "")
        cles = "" if cat == "-" else mots.get(suite, "").replace(" | ", " ")
        if cat != "-" and not nom:
            print("sans nom français :", suite, l.split("#")[1])
            nom = re.sub(r"^\S+ E[\d.]+ ", "", l.split("#", 1)[1].strip())
        lignes.append(f"{complete}\t{police.getGlyphID(g[0])}\t{cat}\t{nom}\t{cles}")
        premiers.add(ord(suite[0]))
        suivants.update(map(ord, suite[1:]))
    (ICI / "index.tsv").write_text("\n".join(lignes) + "\n")
    police_vide("emoji-place", 1330, premiers)
    police_vide("emoji-suite", 0, suivants | {0xFE0F})
    print(len(lignes), "emojis")


main(*sys.argv[1:])
