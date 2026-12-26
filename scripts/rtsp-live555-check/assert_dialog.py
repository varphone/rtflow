#!/usr/bin/env python3
"""Assert RTSP dialogue probe outcomes (live555 reference vs rtflow).

Usage: assert_dialog.py <live555-mkv.jsonl> <live555-264.jsonl> <rtflow.jsonl>
Common expectations hold for every target; the per-target tables pin the
documented strictness divergences (see the audit report) so a silent
behavior change in either server fails this check.
"""
import json, sys

COMMON = {
    'options_star': 200, 'options_url': 200, 'describe_agg': 200,
    'describe_track': 404, 'describe_missing': 404, 'describe_no_cseq': 400,
    'play_without_setup': 454, 'setup_unknown_track': 404,
    'setup_missing_transport': 461, 'setup_track0': 200, 'play_agg': 200,
    'get_parameter_session': 200, 'set_parameter': 200, 'pause': 200,
    'play_now': 200, 'play_bounded': 200, 'teardown': 200,
    'setup_tcp': 200, 'play_tcp': 200, 'teardown_tcp': 200,
}
RTFLOW_ONLY = {
    'options_rtsp2': 505, 'describe_rtsp2': 505, 'describe_bad_accept': 406,
    'unknown_method': 501, 'setup_bad_transport_port': 461,
    'get_parameter_nosession': 200, 'play_seek5': 457, 'play_clock_past': 457,
}
LIVE555_ONLY = {
    'options_rtsp2': 200, 'describe_rtsp2': 200, 'describe_bad_accept': 200,
    'unknown_method': 405, 'setup_bad_transport_port': 200,
    'get_parameter_nosession': 454, 'play_seek5': 200, 'play_clock_past': 200,
}

def load(path):
    out = {}
    for line in open(path):
        r = json.loads(line)
        out[r['probe']] = r
    return out

def main():
    targets = [('live555-mkv', LIVE555_ONLY, load(sys.argv[1])),
               ('live555-264', LIVE555_ONLY, load(sys.argv[2])),
               ('rtflow', RTFLOW_ONLY, load(sys.argv[3]))]
    failures = 0
    checks = 0
    def expect(target, recs, probe, want):
        nonlocal failures, checks
        checks += 1
        got = recs.get(probe, {}).get('status')
        ok = got == want
        if not ok: failures += 1
        print(f"{'PASS' if ok else 'FAIL'} {target} {probe} want={want} got={got}")
    for name, specific, recs in targets:
        for probe, want in COMMON.items():
            expect(name, recs, probe, want)
        for probe, want in specific.items():
            expect(name, recs, probe, want)
    # live555 flushes interleaved media before its PLAY response (its own
    # client demuxes it); rtflow answers first. Pin both facts.
    checks += 1
    l5_skip = targets[0][2].get('play_tcp', {}).get('skipped')
    if not (isinstance(l5_skip, int) and l5_skip >= 1):
        failures += 1
        print(f'FAIL live555-mkv play_tcp skipped>=1 got={l5_skip}')
    else:
        print(f'PASS live555-mkv play_tcp skipped>=1 got={l5_skip}')
    checks += 1
    rt_skip = targets[2][2].get('play_tcp', {}).get('skipped')
    if rt_skip != 0:
        failures += 1
        print(f'FAIL rtflow play_tcp skipped==0 got={rt_skip}')
    else:
        print('PASS rtflow play_tcp skipped==0 got=0')
    print(f'DIALOG_ASSERT checks={checks} failures={failures}')
    return 1 if failures else 0

if __name__ == '__main__':
    sys.exit(main())
