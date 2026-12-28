#!/usr/bin/env python3
"""Écrit dans <dossier> la liste des bibliothèques CUDA que voxbridge
télécharge (nvidia.txt, lue par nvidia.rs et packaging/AppRun) et leur licence
(nvidia-licence.txt) : celles auxquelles le programme est lié, telles que ldd
les donne, retrouvées chez PyPI d'après la version que porte leur nom.

    liste_nvidia.py <dossier> <bibliothèque>...

Le sommaire de chaque archive de PyPI suffit à vérifier (taille, CRC-32) qu'elle
contient les mêmes : rien d'autre n'en est téléchargé. Une liste déjà écrite pour
ces bibliothèques, par ce même script, est gardée, sans connexion."""

import hashlib
import io
import json
import sys
import urllib.error
import urllib.request
import zipfile
import zlib
from pathlib import Path

# Paquet de PyPI qui contient chacune. Son nom finit par la version majeure de
# CUDA (`-cu12`) jusqu'à la 12, plus ensuite.
PACKAGES = {
    "libcublas": "nvidia-cublas",
    "libcublasLt": "nvidia-cublas",
    "libcurand": "nvidia-curand",
    "libcudart": "nvidia-cuda-runtime",
}


class Remote(io.RawIOBase):
    """Fichier en ligne, lu par morceaux."""

    def __init__(self, url, size):
        self.url, self.size, self.at = url, size, 0

    def readable(self):
        return True

    def seekable(self):
        return True

    def tell(self):
        return self.at

    def seek(self, to, whence=io.SEEK_SET):
        self.at = to + (0, self.at, self.size)[whence]
        return self.at

    def readinto(self, buf):
        end = min(self.at + len(buf), self.size)
        if end <= self.at:
            return 0
        asked = {"Range": f"bytes={self.at}-{end - 1}"}
        request = urllib.request.Request(self.url, headers=asked)
        with urllib.request.urlopen(request, timeout=30) as answer:
            if answer.status != 206:
                sys.exit(f"{self.url} : lecture par morceaux refusée")
            data = answer.read()
        buf[: len(data)] = data
        self.at += len(data)
        return len(data)


def version(path):
    """`libcublas.so.12.4.5.8` → `12.4.5.8`."""
    return path.resolve(strict=True).name.split(".so.")[1]


def published(package, number, major):
    """L'archive de cette version, et le nom du paquet qui la contient."""
    for name in (f"{package}-cu{major}", package):
        about = f"https://pypi.org/pypi/{name}/{number}/json"
        try:
            with urllib.request.urlopen(about, timeout=30) as answer:
                files = json.load(answer)["urls"]
        except urllib.error.HTTPError as e:
            if e.code != 404:
                raise
            continue
        for file in files:
            if "manylinux" in file["filename"] and "x86_64" in file["filename"]:
                return name, file
    sys.exit(f"{package} {number} : absent de PyPI")


def member(archive, found):
    """Le seul fichier de l'archive qui convient."""
    names = [name for name in archive.namelist() if found(name)]
    if len(names) != 1:
        sys.exit(f"{archive.filename} : {names or 'fichier attendu absent'}")
    return names[0]


def line(inside, data):
    name, digest = Path(inside).name, hashlib.sha256(data).hexdigest()
    return f"fichier {name} {len(data)} {digest} {inside}"


def wheel(package, libs, major):
    """Les lignes d'une archive, et la licence qu'elle contient."""
    [number] = {version(path) for path in libs}
    package, file = published(package, number, major)
    archive = zipfile.ZipFile(io.BufferedReader(Remote(file["url"], file["size"]), 1 << 16))
    digest = file["digests"]["sha256"]
    lines = [f"roue {file['filename']} {file['size']} {digest} {file['url']}"]
    for path in libs:
        inside = member(archive, lambda name: Path(name).name == path.name)
        entry, data = archive.getinfo(inside), path.read_bytes()
        if (entry.file_size, entry.CRC) != (len(data), zlib.crc32(data)):
            sys.exit(f"{file['filename']} : {path.name} n'est pas celle installée ({path})")
        lines.append(line(inside, data))
    print(f"{package} {number}")
    inside = member(archive, lambda name: ".dist-info/" in name and name.endswith("/License.txt"))
    licence = archive.read(inside)
    return lines, line(inside, licence), licence


def main():
    out, paths = Path(sys.argv[1]), sorted(map(Path, sys.argv[2:]))
    listed, licence_out = out / "nvidia.txt", out / "nvidia-licence.txt"
    # Un script changé écrit peut-être une autre liste : la sienne porte son
    # empreinte (les dates, git les change).
    written_by = out / "liste_nvidia.sha256"
    script = hashlib.sha256(Path(__file__).read_bytes()).hexdigest()
    whole = all(file.exists() for file in (listed, licence_out, written_by))
    known = listed.read_text() if whole and written_by.read_text() == script else ""
    digests = {hashlib.sha256(path.read_bytes()).hexdigest() for path in paths}
    words = [line.split(" ") for line in known.splitlines()]
    if digests == {w[3] for w in words if w[0] == "fichier" and ".so." in w[1]}:
        print(f"bibliothèques NVIDIA : liste gardée ({words[0][0]})")
        return
    packages = {}
    for path in paths:
        packages.setdefault(PACKAGES[path.name.split(".so.")[0]], []).append(path)
    [cuda] = packages["nvidia-cuda-runtime"]
    lines, text = [], None
    for package, libs in packages.items():
        found, licence_line, licence = wheel(package, libs, version(cuda).split(".")[0])
        lines += found
        # La même dans toutes : gardée une fois.
        if text is None:
            lines.append(licence_line)
            text = licence
        elif licence != text:
            sys.exit(f"{package} : autre licence que les précédentes")
    out.mkdir(parents=True, exist_ok=True)
    licence_out.write_bytes(text)
    # Dossier des bibliothèques téléchargées : la version de CUDA, puis celle de
    # chaque autre paquet, qui peut changer sans elle.
    others = [version(libs[0]) for libs in packages.values() if cuda not in libs]
    folder = "cuda-" + "+".join([version(cuda), *others])
    listed.write_text("\n".join([folder, *lines]) + "\n")
    # En dernier : la liste et la licence sont écrites.
    written_by.write_text(script)


main()
