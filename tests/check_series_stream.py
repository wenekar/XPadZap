"""Device-free Rust simulator → engine JSON → GUI contract test. Requires private MERL in XPADZAP_FW_DIR."""
import json
import os
from pathlib import Path
import subprocess
import sys

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / 'app'))
import main


def accepted(events):
    evidence = main.FlashEvidence('5.9.2709', '5.23.6', main.SERIES_MODEL, main.SERIES_FILE)
    return all(evidence.accept(main.engine_object(json.dumps(e))) for e in events)


def check():
    result = subprocess.run(['cargo', 'test', '--frozen', '--release', '--features', 'flash', 'series_gui_stream',
                             '--', '--ignored', '--nocapture', '--quiet'], cwd=ROOT, check=True, capture_output=True,
                            env=dict(os.environ, XPADZAP_TEST_STREAM='1'), text=True)
    marker = 'XPADZAP_SIMULATED_STREAM '
    streams = [json.loads(line.partition(marker)[2]) for line in result.stdout.splitlines() if marker in line]
    assert len(streams) == 2, 'expected a clean run and a restart-only BEGIN(4) run'
    for sessions, events in enumerate(streams, 4):
        assert events[-1]['sessions'] == sessions and events[-1]['commits_acknowledged'] == 3
        assert [e['stage'] for e in events if e.get('done') == 1] == [4, 3, 2]
        assert accepted(events), 'GUI rejected the Rust simulator stream'
        for i, event in enumerate(events):
            if event.get('event') in ('matched', 'verify') or event.get('done') == 1:
                assert not accepted(events[:i] + events[i + 1:]), f'GUI accepted missing evidence at {i}'
        assert not accepted(events[:-1] + [dict(events[-1], commits_acknowledged=2)])
        print(f'Accepted {sessions} simulated USB sessions, 286 blocks and 3 commits; rejected incomplete streams')


if __name__ == '__main__':
    check()
