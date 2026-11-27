"""Read the linked DWARF 4 line sequences in the corpus' SBF debug sidecars."""

import ast
import re
import subprocess
from bisect import bisect_right
from pathlib import Path


def tool(*args):
    return subprocess.check_output(args, text=True, stderr=subprocess.DEVNULL)


def read_locations(elf, pcs):
    sections = tool("llvm-readelf", "-SW", elf)
    match = re.search(r"\s\.text\s+PROGBITS\s+([0-9a-f]+)\s+[0-9a-f]+\s+([0-9a-f]+)", sections)
    start, size = (int(value, 16) for value in match.groups())
    sequences = []
    rows = []
    for line in tool("llvm-dwarfdump", "--debug-line", elf).splitlines():
        line = line.strip()
        if line.startswith("debug_line["):
            files, directories = {}, {0: Path()}
        elif line.startswith("include_directories["):
            index, value = line.split(" = ")
            directories[int(index.split("[")[1][:-1])] = Path(ast.literal_eval(value))
        elif line.startswith("file_names["):
            index = int(line.split("[")[1].split("]")[0])
        elif line.startswith("name:"):
            name = ast.literal_eval(line.split(":", 1)[1].strip())
        elif line.startswith("dir_index:"):
            files[index] = directories[int(line.split(":")[1])] / name
        elif line.startswith("0x"):
            address, number, _, file, *_ = line.split()
            rows.append((int(address, 16), (str(files[int(file)]), int(number)) if int(number) else None))
            if "end_sequence" in line:
                # Discarded functions have sequences starting below this ELF's .text.
                if rows[0][0] >= start:
                    assert rows[-1][0] <= start + size
                    sequences.append(rows)
                rows = []
    assert not rows
    sequences.sort(key=lambda seq: seq[0][0])
    assert all(a[-1][0] <= b[0][0] for a, b in zip(sequences, sequences[1:]))
    result = {}
    for pc in pcs:
        address = start + pc * 8
        index = bisect_right(sequences, address, key=lambda seq: seq[0][0]) - 1
        if index < 0 or address >= sequences[index][-1][0]:
            result[pc] = None
        else:
            seq = sequences[index]
            result[pc] = seq[bisect_right(seq, address, key=lambda row: row[0]) - 1][1]
    return result


def classify(location, expected):
    if not expected:
        return "extra_line" if location else "correct_unmapped"
    if not location:
        return "missed_line"
    reported, number = location
    wanted, line = expected
    paths_match = (
        reported == wanted
        or (Path(wanted).is_absolute() and not Path(reported).is_absolute() and wanted.endswith("/" + reported))
        or (Path(reported).is_absolute() and not Path(wanted).is_absolute() and reported.endswith("/" + wanted))
    )
    return "correct_line" if paths_match and number == line else "wrong_line"
