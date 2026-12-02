"""Build the C++ differential oracle and benchmark from this checkout's engine."""
from pathlib import Path
import os
import subprocess
import tempfile

CRATE = Path(__file__).resolve().parents[1]
QCOMMON = CRATE.parents[2] / "code/qcommon"


def section(text, start, end):
    return text[text.index(start):text.index(end, text.index(start))]


def engine_reference():
    msg = (QCOMMON / "msg.cpp").read_text()
    math = (QCOMMON / "q_math.c").read_text()
    return '\n'.join((
        '#include "q_shared.h"',
        '#define NET_MESSAGE_PROFILING 0',
        section(msg, 'static constexpr int MAX_PACKED_COORD =', '// Fixed in OPM'),
        section(msg, 'typedef enum netFieldType_e', 'byte* LittleOffset'),
        section(msg, '#define\tNETF(x)', 'netField_t* MSG_GetEntityStateFields'),
        section(msg, 'int MSG_PackAngle(', 'float MSG_ReadPackedAngle_ver_15'),
        section(msg, 'qboolean MSG_DeltaNeeded_ver_15(', 'float MSG_ReadPackedAngle_ver_6'),
        section(msg, 'qboolean MSG_DeltaNeeded_ver_6(', 'float MSG_ReadPackedAngle('),
        section(math, 'int Q_clamp_int(', '\n}') + '\n}',
    ))


if __name__ == '__main__':
    target = Path('/tmp/mohaa-target-net')
    subprocess.run(['cargo', 'rustc', '-p', 'mohaa-net', '--lib', '--crate-type', 'staticlib',
                    '--release', '--offline', '--locked'], cwd=CRATE,
                   env={**os.environ, 'CARGO_TARGET_DIR': str(target)}, check=True)
    with tempfile.TemporaryDirectory(dir=target) as scratch:
        path = Path(scratch)
        (path / 'reference.inc').write_text(engine_reference())
        exe = path / 'engine-bench'
        subprocess.run([os.environ.get('CXX', 'c++'), '-std=c++17', '-O3',
                        '-I', str(QCOMMON), '-I', scratch, str(CRATE / 'benches/engine.cpp'),
                        str(target / 'release/libmohaa_net.a'), '-o', str(exe)], check=True)
        subprocess.run([exe], check=True)
