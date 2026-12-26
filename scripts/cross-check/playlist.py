#!/usr/bin/env python3
"""Print one field of an HLS media playlist.

Usage: playlist.py map|seg|count <playlist-file>
  map   -> EXT-X-MAP URI
  seg   -> last media segment URI
  count -> number of media segments
"""
import sys


def main():
    mode = sys.argv[1]
    path = sys.argv[2]
    lines = [line.strip() for line in open(path) if line.strip()]
    segs = [line for line in lines if not line.startswith("#") and ".m4s" in line]
    if mode == "map":
        for line in lines:
            if line.startswith("#EXT-X-MAP"):
                print(line.split(chr(34))[1])
                return 0
        return 1
    if mode == "seg":
        if segs:
            print(segs[-1])
        return 0
    if mode == "count":
        print(len(segs))
        return 0
    return 2


if __name__ == "__main__":
    sys.exit(main())
