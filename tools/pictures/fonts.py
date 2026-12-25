"""Fetches the fonts the pictures are drawn with, and checks each is the one meant."""

import hashlib
import pathlib
import time
import urllib.error
import urllib.request

GOOGLE = "https://raw.githubusercontent.com/google/fonts/8b0a1d0f5983c89bc2b93f1b5fb55f9e252744b5/ofl/spacemono"
NERD = "https://raw.githubusercontent.com/ryanoasis/nerd-fonts/v3.5.1/patched-fonts/NerdFontsSymbolsOnly"

FONTS = {
    f"{GOOGLE}/SpaceMono-Regular.ttf": "95837e182baeeada83368f7748db28357f0a1b75c6b84ff7065b5edf933c8e18",
    f"{GOOGLE}/SpaceMono-Bold.ttf": "405e73d41afb7e5906efce206a326af5c956f38e255f35421c260e861e599c59",
    f"{GOOGLE}/SpaceMono-Italic.ttf": "eca264c8690a91fe837d19a6badf2d88961610c4c8aafcb196526192a9f258c5",
    f"{GOOGLE}/SpaceMono-BoldItalic.ttf": "cdcc95eddee312879a9728494e595f591cb159f3f276d79bc58673dec7e57138",
    f"{NERD}/SymbolsNerdFontMono-Regular.ttf": "fe471e538392f51910faab985fa8e192a39dd3426125edd15b71b3680df0e749",
}


def fetch(address):
    for wait in (2, 5, 10, 20, None):
        try:
            return urllib.request.urlopen(address, timeout=60).read()
        except urllib.error.URLError:
            if wait is None:
                raise

            time.sleep(wait)


if __name__ == "__main__":
    folder = pathlib.Path(__file__).parent / "fonts"
    folder.mkdir(exist_ok=True)

    for address, expected in FONTS.items():
        data = fetch(address)
        found = hashlib.sha256(data).hexdigest()

        if found != expected:
            raise SystemExit(f"{address}\n  expected {expected}\n  found    {found}")

        (folder / address.rsplit("/", 1)[1]).write_bytes(data)
