"""Render TMDS62LEVM setup animations and their full-color posters."""
import argparse
import json
from hashlib import sha256
from pathlib import Path
from tempfile import TemporaryDirectory
from xml.etree import ElementTree

from PIL import Image
from playwright.sync_api import sync_playwright

ARTWORK_DIR = Path(__file__).resolve().parent
STATIC_DETAIL = "j19-leds"
ANIMATIONS = json.loads((ARTWORK_DIR / "animations.json").read_text())
PHOTO_SHA256 = "68e9df4277e3def14b4190ce174a67f6b27e5eb7ecdcd939892a2848869d91d1"
SIZE = (1000, 640)
FPS = 25


def capture(photo, artwork, duration, output, frames, chrome):
    """Serve the local artwork, photograph and LED symbols in a single browser origin."""
    photo_bytes = photo.read_bytes()
    if sha256(photo_bytes).hexdigest() != PHOTO_SHA256:
        raise ValueError("Use the original 2000 × 1125 TI gallery PNG listed in README.md.")
    svg = artwork.read_bytes()
    root = ElementTree.fromstring(svg)
    viewport = {key: int(root.attrib[key]) for key in ("width", "height")}
    with sync_playwright() as playwright:
        browser = playwright.chromium.launch(executable_path=chrome)
        page = browser.new_page(viewport=viewport, device_scale_factor=1)
        origin = "http://artwork.invalid/"
        page.route(origin + artwork.name, lambda route: route.fulfill(
            content_type="image/svg+xml", body=svg))
        page.route(origin + "tmds62levm-top.png", lambda route: route.fulfill(
            content_type="image/png", body=photo_bytes))
        indicators = ARTWORK_DIR / "tmds62levm-indicators.svg"
        page.route(origin + indicators.name, lambda route: route.fulfill(
            content_type="image/svg+xml", path=indicators))
        page.goto(origin + artwork.name)
        page.evaluate("document.fonts.ready")
        page.evaluate("document.documentElement.pauseAnimations()")

        def shot(seconds, destination):
            page.evaluate("""seconds => {
                document.documentElement.setCurrentTime(seconds);
                return new Promise(resolve => requestAnimationFrame(() => resolve()));
            }""", seconds)
            page.screenshot(path=destination)

        shot(max(0, duration - 1 / FPS), output / (artwork.stem + ".png"))
        for frame in range(duration * FPS):
            shot(frame / FPS, frames / f"{frame:03}.png")
        browser.close()


def encode(frames, destination, seconds):
    files = sorted(frames.glob("*.png"))
    # A shared palette keeps the board photo stable while the connectors move.
    # Sampling every half-second includes all cable and caption states.
    samples = files[::12] + [files[-1]]
    swatch = Image.new("RGB", (384, 246 * len(samples)))
    for i, path in enumerate(samples):
        with Image.open(path) as frame:
            swatch.paste(frame.convert("RGB").resize((384, 246), Image.Resampling.NEAREST),
                         (0, 246 * i))
    # These emitters occupy only a few pixels. Downsampling the scene for a
    # global GIF palette can turn their saturated green glow into gray.
    with Image.open(files[-1]) as poster:
        colors = poster.convert("RGB").getcolors(poster.width * poster.height)
    greens = [(r, g, b) for _, (r, g, b) in colors if g > 175 and g - r > 6 and g - b > 30]
    glow_count = min(24, len(greens))
    scene_count = 255 - glow_count
    palette = swatch.quantize(colors=scene_count, method=Image.Quantize.MEDIANCUT)
    if greens:
        glow = Image.new("RGB", (len(greens), 1))
        glow.putdata(greens)
        glow_palette = glow.quantize(colors=glow_count).getpalette()
        palette.putpalette(palette.getpalette()[:3 * scene_count] + glow_palette[:3 * glow_count])
    quantized = []
    for path in files:
        with Image.open(path) as frame:
            quantized.append(frame.convert("RGB").quantize(palette=palette, dither=Image.Dither.NONE))
    # Pillow coalesces repeated holds and encodes changed rectangles. Omitting
    # the GIF loop extension makes playback stop on the final frame.
    quantized[0].save(destination, save_all=True, append_images=quantized[1:],
                      duration=1000 // FPS, disposal=1, optimize=True,
                      palette=palette.getpalette())
    with Image.open(destination) as result:
        assert result.size == SIZE and "loop" not in result.info
        duration = 0
        for i in range(result.n_frames):
            result.seek(i)
            duration += result.info["duration"]
        assert duration == seconds * 1000


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("photo", type=Path, help="original TI gallery PNG")
    parser.add_argument("--chrome", help="installed Chromium executable (default: Playwright Chromium)")
    parser.add_argument("--output", type=Path, default=ARTWORK_DIR.parent / "media")
    names = [*ANIMATIONS, STATIC_DETAIL]
    parser.add_argument("--only", choices=names, action="append",
                        help="render one illustration (repeatable; default: all)")
    args = parser.parse_args()
    args.output.mkdir(parents=True, exist_ok=True)
    for name in args.only or names:
        artwork = ARTWORK_DIR / f"tmds62levm-{name}.svg"
        seconds = 0 if name == STATIC_DETAIL else ANIMATIONS[name]["seconds"]
        with TemporaryDirectory() as tmp:
            frames = Path(tmp)
            capture(args.photo, artwork, seconds, args.output, frames, args.chrome)
            if seconds:
                encode(frames, args.output / (artwork.stem + ".gif"), seconds)


if __name__ == "__main__":
    main()
