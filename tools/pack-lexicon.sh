#!/bin/sh
# Builds the word list and the context tables from free sources, which `fetch-corpora.py` and
# PROVENANCE.md name. Each count goes to a file, never down a pipe: the shell ignores a
# failure there, and would ship half a table.
set -eu

root=$(cd "$(dirname "$0")/.." && pwd)
assets="$root/android/app/src/main/assets"
raw="$root/data/raw"
bin="$root/target/release"
eval "$("$bin/shared_numbers")"

uv run -q --no-project --with spylls==0.1.7 python3 "$root/tools/pack-lexicon.py" "$first_language" "$second_language"
wc -lc "$assets/lexicon.csv"
# CC BY asks for the authors, and a public release carries this list beside the APK.
cat "$raw"/youtube-commons/credits/*.tsv | sort -u > "$raw/credits.tsv"

# No limit on the words read, and a pair seen less than three times is noise.
all_words=2000000000
min_pair=3
mkdir -p "$raw/counts"
for pair in fr:fra en:eng; do
    cat "$raw/youtube-commons/${pair%:*}"/*.txt "$raw/tatoeba/${pair#*:}.txt" > "$raw/counts/text"
    "$bin/ngrams" "$raw/counts/${pair%:*}.txt" $all_words $min_pair < "$raw/counts/text"
done
rm "$raw/counts/text"
"$bin/compile_affinity" "$assets/affinity.bin" 10 0.5 "$raw/counts/fr.txt" "$raw/counts/en.txt"
"$bin/next_words" "$assets/next.tsv" 50 "$raw/counts/fr.txt" "$raw/counts/en.txt"
