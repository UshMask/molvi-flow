"""Build a pruned interpolated Russian trigram ARPA for KenLM.

Input: Tatoeba per-language sentences TSV.bz2 or UTF-8 text, one sentence per line.
No downloads, database access or test phrases.
"""
import argparse
import bz2
import collections
import math
import pathlib
import re


def sentences(path):
    compressed = path.suffix == ".bz2"
    with (bz2.open if compressed else open)(path, "rt", encoding="utf-8-sig") as src:
        for line in src:
            text = line.split("\t", 2)[-1]
            tokens = re.findall("[а-я]+", text.lower().replace("ё", "е"))
            if 1 <= len(tokens) <= 80:
                yield ["<s>", *tokens, "</s>"]


def train(path, output):
    counts = collections.Counter(word for line in sentences(path) for word in line)
    if not counts:
        raise ValueError("Empty corpus")
    vocab = {w for w, n in counts.items() if n >= 3 or w in ("<s>", "</s>")}
    grams = [collections.Counter() for _ in range(3)]
    for line in sentences(path):
        words = [w if w in vocab else "<unk>" for w in line]
        for order, counter in enumerate(grams, 1):
            counter.update(zip(*(words[i:] for i in range(order))))
    grams[0][("<unk>",)] += 1
    total = sum(grams[0].values())
    probs = {key: n / total for key, n in grams[0].items()}
    backoff = {}
    for order in (2, 3):
        counter = grams[order - 1]
        retained = collections.Counter()
        for key, n in list(counter.items()):
            if n < order or key[:-1] not in probs or key[1:] not in probs:
                del counter[key]
            else:
                retained[key[:-1]] += n - 0.75
        for prefix, used in retained.items():
            backoff[prefix] = 1 - used / grams[order - 2][prefix]
        for key, n in counter.items():
            probs[key] = ((n - 0.75) / grams[order - 2][key[:-1]]
                          + backoff[key[:-1]] * probs[key[1:]])
    with output.open("x", encoding="utf-8", newline="\n") as out:
        print("\\data\\", file=out)
        for order, counter in enumerate(grams, 1):
            print(f"ngram {order}={len(counter)}", file=out)
        for order, counter in enumerate(grams, 1):
            print(f"\n\\{order}-grams:", file=out)
            for key in sorted(counter):
                tail = f"\t{math.log10(backoff.get(key, 1)):.6f}" if order < 3 else ""
                print(f"{math.log10(probs[key]):.6f}\t{' '.join(key)}{tail}", file=out)
        print("\n\\end\\", file=out)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("corpus", type=pathlib.Path)
    parser.add_argument("output", type=pathlib.Path)
    args = parser.parse_args()
    train(args.corpus, args.output)
