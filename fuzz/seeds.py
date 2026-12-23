"""Generate starting inputs for rest_authorization. No database or credentials needed."""
import argparse
from pathlib import Path


def seeds():
    # Arbitrary encodes the enum selector as a scaled little-endian u32.
    def case(group, route, actor=0, mode=0, alternate=None, public=False):
        choice = bytes(4) if alternate is None else b"\xff" * 4 + bytes([alternate, 1, 0])
        return bytes([group, route, actor]) + choice + bytes([public, mode])

    for actor in range(4):
        for route in range(45):
            yield case(0, route, actor, public=True)
        for route in (4, 8, 20, 22) if actor != 3 else (3, 6, 12, 14):
            for flags in (1, 2, 4, 8, 16, 32):
                yield case(0, route, actor, public=True, alternate=flags)
    for group in range(5):
        for route in range(18 if group == 0 else 40):
            for actor in (0, 1, 2, 3, 4):
                yield case(group, route, actor)
            if group in (0, 3):
                yield case(group, route, route % 2, mode=1)
    # Exercise read-write access and deletion with a surviving crash.
    for route in range(32, 40):
        yield case(2, route, actor=2, mode=1)
    for route in (1, 16, 17, 25, 26, 30, 31, 37):
        yield case(3, route, mode=1, alternate=3)
    for route in range(4):
        for variant in (0, 1, 2, 4, 8, 16):
            yield case(0, route, variant, mode=2)
        for scenario in range(1, 5):
            yield case(scenario, route, mode=2)
            yield case(0, route, mode=2, alternate=scenario)


def campaign_seeds():
    # libFuzzer's time budget includes processing its initial corpus. Spread
    # the starting cases over public reads, denials, scoped actions and identity.
    modes = {}
    for data in seeds():
        modes.setdefault(data[-2:], []).append(data)
    for cases in modes.values():
        count = min(4, len(cases))
        for index in range(count):
            yield cases[index * len(cases) // count]


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("--campaign", action="store_true", help="Sample four inputs per mode")
    args = parser.parse_args()
    args.directory.mkdir(exist_ok=True, parents=True)
    for data in campaign_seeds() if args.campaign else seeds():
        (args.directory / data.hex()).write_bytes(data)
