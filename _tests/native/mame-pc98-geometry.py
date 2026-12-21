"""Exercise the screen_device restore predicate without building MAME or using firmware."""

import os
from pathlib import Path
import subprocess
import tempfile

root = Path(__file__).resolve().parents[2]
patch = root / "adapters/mame-pc98/patches/0030-check-restored-screen-bounds.patch"
code = "\n".join(line[1:] for line in patch.read_text().splitlines() if line.startswith("+"))
start = code.index("bool screen_device::restored_geometry_valid() const")
predicate = code[start:code.index("\n}", start) + 2]
bounds = code.split("m_screen->set_restore_geometry_bounds(", 1)[1].split(");", 1)[0]
fixture = r"""
#include <cassert>
#include <climits>
#include <initializer_list>
struct screen_device {
    int m_width = 848, m_height = 440, m_restore_max_width, m_restore_max_height;
    struct { int min_x, min_y, max_x, max_y; } m_visarea = {0, 0, 639, 399};
    unsigned char m_curbitmap = 0, m_curtexture = 1;
    void set_restore_geometry_bounds(int w, int h) {
        m_restore_max_width = w;
        m_restore_max_height = h;
    }
    bool restored_geometry_valid() const;
};
""" + predicate + """
int main() {
    screen_device s;
    s.set_restore_geometry_bounds(""" + bounds + """);
    assert(s.restored_geometry_valid());
    for (int v : {0, -1, 6673, INT_MAX}) {
        auto a = s;
        a.m_width = v;
        assert(!a.restored_geometry_valid());
    }
    s.m_width = 6672;
    s.m_height = 2360;
    s.m_visarea = {0, 63, 4111, 2108};
    assert(s.restored_geometry_valid());
    for (int v : {0, -1, 2361, INT_MAX}) {
        auto a = s;
        a.m_height = v;
        assert(!a.restored_geometry_valid());
    }
    s.m_visarea.min_y = -1;
    assert(!s.restored_geometry_valid());
    s.m_visarea.min_y = 0;
    s.m_visarea.max_y = s.m_height;
    assert(!s.restored_geometry_valid());
    s.m_visarea.max_y = 399;
    s.m_curbitmap = 2;
    assert(!s.restored_geometry_valid());
    s.m_curbitmap = 0;
    s.m_curtexture = 2;
    assert(!s.restored_geometry_valid());
}
"""

with tempfile.TemporaryDirectory() as work:
    output = Path(work) / "geometry"
    subprocess.run(
        [os.environ.get("CXX", "c++"), "-std=c++17", "-Wall", "-Wextra", "-Werror",
         "-x", "c++", "-", "-o", output], input=fixture, text=True, check=True,
    )
    subprocess.run([output], check=True)
