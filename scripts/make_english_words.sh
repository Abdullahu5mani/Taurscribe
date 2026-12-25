#!/bin/sh
# Rebuilds src-tauri/resources/english_words.txt.gz, the English word list the
# meeting name correction (src-tauri/src/meetings/known_names.rs) uses so it never turns
# an ordinary word into a name. Source: Webster's Second International
# (/usr/share/dict/words on macOS; its copyright has lapsed), plus words of
# casual speech it lacks. Run on a Mac.
set -eu
out="$(dirname "$0")/../src-tauri/resources/english_words.txt.gz"
{
    tr 'A-Z' 'a-z' < /usr/share/dict/words
    printf '%s\n' nah yep yup nope gonna wanna gotta kinda sorta dunno lemme gimme \
        hmm mhm uh um okay yeah email emails online app apps website laptop
} | grep -E '^[a-z]{3,14}$' | LC_ALL=C sort -u | gzip -9n > "$out"
echo "wrote $out"
