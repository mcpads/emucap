#!/usr/bin/env python3
"""Compile production control-table writes against Mesen's bundled Lua runtime."""
import argparse
from pathlib import Path
import re
import subprocess
import tempfile

ROOT = Path(__file__).resolve().parents[2]


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--native-root', type=Path, default=ROOT/'adapters/mesen2/work/mesen')
    parser.add_argument('--lua-api', type=Path)
    parser.add_argument('--expect-truncation', action='store_true')
    args = parser.parse_args()
    native = args.native_root.resolve()
    source = (args.lua_api or native/'Core/Debugger/LuaApi.cpp').read_text()
    macros = '\n'.join(line for line in source.splitlines() if line.startswith('#define lua_push'))
    body = source.split('int LuaApi::GetControlState(lua_State* lua)', 1)[1].split('\n}', 1)[0]
    writes = '\n'.join(line for line in body.splitlines()
        if re.search(r'lua_push\w+value\([^,]+, (?:\(int\))?state\.', line))
    program = r'''
#include "lua.hpp"
#include <cstdint>
#include <cstdio>
MACROS
struct State {
    uint64_t Generation, InstructionBoundaries, HaltedCpuSteps, PpuCycles, MonotonicMs;
    int InstructionRemaining=-1, PpuRemaining=-1, Type=0;
    bool DspAccess=false, Halted=true;
};
int main() {
    lua_State* lua=luaL_newstate();
    const uint64_t values[]={0,2147483647ULL,2147483648ULL,4294967295ULL,
        4294967296ULL,9007199254740993ULL,9223372036854775807ULL};
    const char* fields[]={"generation","instructionBoundaries","haltedCpuSteps","ppuCycles","monotonicMs"};
    bool mismatch=false;
    for(auto expected:values) {
        State state{expected,expected,expected,expected,expected};
        lua_newtable(lua);
WRITES
        for(auto field:fields) {
            lua_getfield(lua,-1,field);
            auto actual=lua_tointeger(lua,-1);
            if(!lua_isinteger(lua,-1) || actual!=(lua_Integer)expected) {
                std::printf("%s expected=%llu actual=%lld\n",field,(unsigned long long)expected,(long long)actual);
                mismatch=true;
            }
            lua_pop(lua,1);
        }
        lua_getfield(lua,-1,"instructionRemaining");
        if(lua_tointeger(lua,-1)!=-1) return 2;
        lua_pop(lua,2);
    }
    lua_close(lua);
    return mismatch?1:0;
}
'''.replace('MACROS', macros).replace('WRITES', writes)
    objects = sorted((native/'Lua').glob('*.o'))
    if not objects:
        raise RuntimeError('Build the patched native host first (bundled Lua objects required)')
    with tempfile.TemporaryDirectory(prefix='emucap-counter-width-') as tmp:
        tmp = Path(tmp); cpp = tmp/'counter.cpp'; binary=tmp/'counter'
        cpp.write_text(program)
        subprocess.run(['c++','-std=c++17','-I'+str(native/'Lua'),str(cpp),
            *map(str,objects),'-o',str(binary)],check=True)
        result=subprocess.run([str(binary)])
        assert result.returncode == (1 if args.expect_truncation else 0), result.returncode
    print('Confirmed 32-bit truncation' if args.expect_truncation else 'Native Lua integer boundaries and signed sentinel passed')


if __name__ == '__main__':
    main()
