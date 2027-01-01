#!/usr/bin/env python3
"""Make small test books for trying the app on a device: an EPUB 3 with narration (Media Overlays,
for read-along), a CBZ comic and an M4B audiobook with chapters. All text is original; the voice is
the macOS `say` command. Needs macOS (`say`) and ffmpeg.

    packaging/android/make-test-media.py OUT_DIR
    adb shell mkdir -p /sdcard/Download/echobook-test
    adb push OUT_DIR/. /sdcard/Download/echobook-test/
"""
import json
import subprocess
import sys
import tempfile
import zipfile
from pathlib import Path

CHAPTERS = [
    ("The Lighthouse", [
        "The lighthouse stood at the end of a long stone pier.",
        "Every evening the keeper climbed the spiral stairs.",
        "She lit the lamp and watched the boats come home.",
    ]),
    ("The Storm", [
        "One night the wind began to howl across the water.",
        "The waves rose higher than the keeper had ever seen.",
        "But the light kept turning, and every boat came home safe.",
    ]),
]


def run(*args):
    subprocess.run(args, check=True, capture_output=True)


def duration_ms(path):
    out = subprocess.run(["ffprobe", "-v", "error", "-show_entries", "format=duration", "-of", "json", str(path)],
                         check=True, capture_output=True, text=True).stdout
    return int(float(json.loads(out)["format"]["duration"]) * 1000)


def narrate(sentences, tmp, stem):
    """One AAC file for the sentences, and each sentence's (begin, end) in ms."""
    parts, clips, at = [], [], 0
    for i, s in enumerate(sentences):
        aiff = tmp / f"{stem}-{i}.aiff"
        run("say", "-o", str(aiff), s)
        wav = tmp / f"{stem}-{i}.wav"
        # A short pause after each sentence, at one sample rate, so the parts join cleanly.
        run("ffmpeg", "-y", "-i", str(aiff), "-af", "apad=pad_dur=0.3", "-ar", "22050", "-ac", "1", str(wav))
        d = duration_ms(wav)
        clips.append((at, at + d))
        at += d
        parts.append(wav)
    listing = tmp / f"{stem}.txt"
    listing.write_text("".join(f"file '{p}'\n" for p in parts))
    m4a = tmp / f"{stem}.m4a"
    run("ffmpeg", "-y", "-f", "concat", "-safe", "0", "-i", str(listing), "-c:a", "aac", "-b:a", "64k", str(m4a))
    return m4a, clips


def clock(ms):
    return f"{ms // 3600000}:{ms // 60000 % 60:02}:{ms // 1000 % 60:02}.{ms % 1000:03}"


def epub(out, tmp):
    manifest, spine, files = [], [], {}
    for n, (title, sentences) in enumerate(CHAPTERS, 1):
        audio, clips = narrate(sentences, tmp, f"ch{n}")
        body = "".join(f'<span id="s{i}">{s}</span> ' for i, s in enumerate(sentences))
        files[f"OEBPS/ch{n}.xhtml"] = (
            '<?xml version="1.0" encoding="utf-8"?>\n<html xmlns="http://www.w3.org/1999/xhtml" '
            f'xmlns:epub="http://www.idpf.org/2007/ops"><head><title>{title}</title></head><body>'
            f"<h1>{title}</h1><p>{body}</p></body></html>").encode()
        pars = "".join(
            f'<par id="p{i}"><text src="ch{n}.xhtml#s{i}"/>'
            f'<audio src="audio/ch{n}.m4a" clipBegin="{clock(b)}" clipEnd="{clock(e)}"/></par>'
            for i, (b, e) in enumerate(clips))
        files[f"OEBPS/ch{n}.smil"] = (
            '<?xml version="1.0" encoding="utf-8"?>\n<smil xmlns="http://www.w3.org/ns/SMIL" '
            f'xmlns:epub="http://www.idpf.org/2007/ops" version="3.0"><body><seq>{pars}</seq></body></smil>').encode()
        files[f"OEBPS/audio/ch{n}.m4a"] = audio.read_bytes()
        manifest += [
            f'<item id="ch{n}" href="ch{n}.xhtml" media-type="application/xhtml+xml" media-overlay="mo{n}"/>',
            f'<item id="mo{n}" href="ch{n}.smil" media-type="application/smil+xml"/>',
            f'<item id="a{n}" href="audio/ch{n}.m4a" media-type="audio/mp4"/>',
        ]
        spine.append(f'<itemref idref="ch{n}"/>')
    nav_items = "".join(f'<li><a href="ch{n}.xhtml">{t}</a></li>' for n, (t, _) in enumerate(CHAPTERS, 1))
    files["OEBPS/nav.xhtml"] = (
        '<?xml version="1.0" encoding="utf-8"?>\n<html xmlns="http://www.w3.org/1999/xhtml" '
        'xmlns:epub="http://www.idpf.org/2007/ops"><head><title>Contents</title></head><body>'
        f'<nav epub:type="toc"><ol>{nav_items}</ol></nav></body></html>').encode()
    manifest.append('<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>')
    files["OEBPS/content.opf"] = (
        '<?xml version="1.0" encoding="utf-8"?>\n<package xmlns="http://www.idpf.org/2007/opf" version="3.0" '
        'unique-identifier="id"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/">'
        '<dc:identifier id="id">urn:uuid:5f0c6b1e-echobook-test</dc:identifier>'
        '<dc:title>The Lighthouse Keeper</dc:title><dc:creator>EchoBook Tests</dc:creator>'
        '<dc:language>en</dc:language><meta property="dcterms:modified">2027-01-01T00:00:00Z</meta>'
        '<meta property="media:active-class">-epub-media-overlay-active</meta>'
        f'</metadata><manifest>{"".join(manifest)}</manifest><spine>{"".join(spine)}</spine></package>').encode()
    with zipfile.ZipFile(out, "w") as z:
        z.writestr("mimetype", "application/epub+zip", compress_type=zipfile.ZIP_STORED)
        z.writestr("META-INF/container.xml",
                   '<?xml version="1.0"?><container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">'
                   '<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>'
                   '</rootfiles></container>')
        for name, data in files.items():
            z.writestr(name, data, compress_type=zipfile.ZIP_DEFLATED)


def cbz(out, tmp):
    colours = ["0x3F51B5", "0x009688", "0xFF9800", "0x9C27B0", "0xE91E63"]
    with zipfile.ZipFile(out, "w") as z:
        for i, c in enumerate(colours, 1):
            png = tmp / f"page{i:02}.png"
            run("ffmpeg", "-y", "-f", "lavfi", "-i", f"color=c={c}:s=800x1200", "-vf",
                f"drawbox=x=100:y=150:w=600:h=900:color=white@0.85:t=fill,"
                f"drawbox=x={80 * i}:y={200 * i}:w=120:h=120:color=black:t=fill",
                "-frames:v", "1", str(png))
            z.write(png, f"page{i:02}.png")


def m4b(out, tmp):
    parts, marks, at = [], [], 0
    for n, (title, sentences) in enumerate(CHAPTERS, 1):
        audio, _ = narrate(sentences, tmp, f"book{n}")
        parts.append(audio)
        d = duration_ms(audio)
        marks.append((title, at, at + d))
        at += d
    listing = tmp / "book.txt"
    listing.write_text("".join(f"file '{p}'\n" for p in parts))
    meta = tmp / "chapters.txt"
    meta.write_text(";FFMETADATA1\ntitle=The Lighthouse Keeper\nartist=EchoBook Tests\n" + "".join(
        f"[CHAPTER]\nTIMEBASE=1/1000\nSTART={b}\nEND={e}\ntitle={t}\n" for t, b, e in marks))
    run("ffmpeg", "-y", "-f", "concat", "-safe", "0", "-i", str(listing), "-i", str(meta),
        "-map_metadata", "1", "-map_chapters", "1", "-c:a", "aac", "-b:a", "64k", "-f", "mp4", str(out))


def main():
    out = Path(sys.argv[1])
    out.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory() as t:
        tmp = Path(t)
        epub(out / "lighthouse-read-along.epub", tmp)
        cbz(out / "shapes.cbz", tmp)
        m4b(out / "lighthouse.m4b", tmp)
    for p in sorted(out.iterdir()):
        print(p, p.stat().st_size)


if __name__ == "__main__":
    main()
