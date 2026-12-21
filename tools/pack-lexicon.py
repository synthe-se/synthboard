"""Builds the keyboard's word list: `word,weight,language` lines, French then English.

The words and first weights are Android's own lists. Those are drawn from an encyclopedia,
so French weights are averaged with how often each word is said in the YouTube-Commons
transcripts, and words said there that the list lacks come in if the spelling dictionary
knows them. Run with `uv run --with spylls==0.1.7 python3 tools/pack-lexicon.py FRENCH ENGLISH`,
the two language bits.
"""
import collections
import gzip
import math
import pathlib
import re
import sys

from spylls.hunspell import Dictionary

ROOT = pathlib.Path(__file__).resolve().parent.parent
RAW = ROOT / "data/raw"
FRENCH, ENGLISH = sys.argv[1:3]
# A weight is a log: this many points for each nat, as in `synthswipe::context`.
WEIGHT_PER_NAT = 16.0
# Written and spoken use count alike.
SPOKEN_SHARE = 0.5
# Said this often in 68 million words, a word is no slip of the transcription.
MIN_SAID = 20
# Below the first, a word costs memory and wins no gesture. Below the second it belongs to
# no language, so that `il` in the English list does not make it English.
MIN_WEIGHT, MIN_OWN_WEIGHT = 20, 50
WORD = re.compile(r"[^\W_]+(?:-[^\W_]+)*['’]?")


def android(name):
    words = {}
    with gzip.open(RAW / f"aosp/{name}_wordlist.combined.gz", "rt", encoding="utf-8") as lines:
        for line in lines:
            if found := re.match(r" word=(.*?),f=(\d+),", line):
                words[found[1]] = max(words.get(found[1], 0), int(found[2]))
    return words


def lowered(word):
    return word[0].lower() + word[1:]


def said(paths):
    """Counts words as they are written, so that `Pierre` and `pierre` each have their own."""
    counts, opening = collections.Counter(), collections.Counter()
    for path in paths:
        with path.open(encoding="utf-8") as lines:
            for line in lines:
                for index, word in enumerate(WORD.findall(line)):
                    word = word.replace("’", "'")
                    # The capital that opens a sentence says nothing of the word.
                    opens = index == 0 and word[0].isupper() and not word[1:].isupper()
                    (opening if opens else counts)[word] += 1
    # Such a word is shared out as it is written elsewhere.
    shares = {}
    for word, count in opening.items():
        capital, plain = counts[word], counts[lowered(word)]
        share = capital / (capital + plain) if capital + plain else 0.0
        shares[word] = count * share
        shares[lowered(word)] = shares.get(lowered(word), 0) + count * (1 - share)
    for word, count in shares.items():
        counts[word] += count
    return counts


def spoken(words, counts, spelled):
    written_total = sum(math.exp(weight / WEIGHT_PER_NAT) for weight in words.values())
    said_total = sum(counts.values())
    odds = {
        word: (1 - SPOKEN_SHARE) * math.exp(weight / WEIGHT_PER_NAT) / written_total + SPOKEN_SHARE * counts[word] / said_total
        for word, weight in words.items()
    }
    for word, count in counts.items():
        if word not in odds and count >= MIN_SAID and len(word) > 1 and word == word.lower() and spelled(word):
            odds[word] = SPOKEN_SHARE * count / said_total
    best, highest = max(odds.values()), max(words.values())
    return {word: max(0, round(highest + WEIGHT_PER_NAT * math.log(odd / best))) for word, odd in odds.items()}


dictionary = Dictionary.from_files(str(RAW / "grammalecte/fr"))
french = spoken(android("fr"), said(sorted((RAW / "youtube-commons/fr").glob("*.txt"))), dictionary.lookup)
out = ROOT / "android/app/src/main/assets/lexicon.csv"
fresh = out.with_suffix(".new")
with fresh.open("w", encoding="utf-8") as lines:
    for words, language in ((french, FRENCH), (android("en_US"), ENGLISH)):
        for word, weight in words.items():
            if weight >= MIN_WEIGHT:
                lines.write(f"{word},{weight},{language if weight >= MIN_OWN_WEIGHT else 0}\n")
fresh.rename(out)
