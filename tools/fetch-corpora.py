"""Fetches the free texts that word weights and context tables are counted from.

Tatoeba's sentences, and the YouTube-Commons transcripts kept in their own language: the
others are machine translations. Writes one text per shard, with the channels to credit,
and keeps no shard. Run with `uv run --with pyarrow==27.0.0 python3 tools/fetch-corpora.py`.
"""
import bz2
import concurrent.futures
import pathlib
import re
import subprocess

import pyarrow.parquet as parquet

ROOT = pathlib.Path(__file__).resolve().parent.parent / "data/raw"
REVISION = "9addbabbfcd7409acbcd11a3b59ec2aef6da7eb0"
SHARDS = f"https://huggingface.co/datasets/PleIAs/YouTube-Commons/resolve/{REVISION}"
TATOEBA = "https://downloads.tatoeba.org/exports/per_language"
# Every sixth of the 441 shards, and the first four read: 68 million words of French.
CHOSEN = sorted({*range(1, 441, 6), 0, 100, 200, 300})
# English is ten times as common, so each shard gives no more of it than this.
ENGLISH_WORDS = 2_000_000
PARALLEL = 3
COLUMNS = ["text", "original_language", "transcription_language", "channel", "channel_id", "license"]


def download(url, path):
    part = path.with_name(path.name + ".part")
    subprocess.run(["curl", "-fsSL", "--retry", "8", "-o", part, url], check=True)
    part.rename(path)


def clean(text):
    # A transcript names its sounds in brackets, and cuts `l' histoire` after the apostrophe.
    text = re.sub(r"\[[^\]]{0,40}\]", " ", text)
    return " ".join(re.sub(r"([’'])\s+", r"\1", text).split())


def shard(index):
    base = ROOT / "youtube-commons"
    credits = base / "credits" / f"{index}.tsv"
    if credits.exists():
        return
    source = base / f"cctube_{index}.parquet"
    if not source.exists():
        download(f"{SHARDS}/{source.name}", source)
    texts = {language: (base / language / f"{index}.txt").open("w", encoding="utf-8") for language in ("fr", "en")}
    english, channels = 0, set()
    for batch in parquet.ParquetFile(source).iter_batches(batch_size=4096, columns=COLUMNS):
        for row in batch.to_pylist():
            language = row["original_language"]
            if language not in texts or row["transcription_language"] != language:
                continue
            if "Creative Commons" not in (row["license"] or "") or (language == "en" and english > ENGLISH_WORDS):
                continue
            text = clean(row["text"] or "")
            english += len(text.split()) if language == "en" else 0
            texts[language].writelines(line + "\n" for line in re.split(r"(?<=[.!?])\s+", text))
            channels.add((row["channel_id"], " ".join((row["channel"] or "").split())))
    for text in texts.values():
        text.close()
    source.unlink()
    credits.write_text("".join(f"{key}\t{name}\n" for key, name in sorted(channels)), encoding="utf-8")


for folder in ("youtube-commons/fr", "youtube-commons/en", "youtube-commons/credits", "tatoeba"):
    (ROOT / folder).mkdir(parents=True, exist_ok=True)
for language in ("fra", "eng"):
    target = ROOT / "tatoeba" / f"{language}.txt"
    if not target.exists():
        archive = target.with_suffix(".tsv.bz2")
        download(f"{TATOEBA}/{language}/{language}_sentences.tsv.bz2", archive)
        with bz2.open(archive, "rt", encoding="utf-8") as lines:
            target.write_text("".join(line.rstrip("\n").split("\t")[2] + "\n" for line in lines), encoding="utf-8")
with concurrent.futures.ThreadPoolExecutor(PARALLEL) as pool:
    list(pool.map(shard, CHOSEN))
