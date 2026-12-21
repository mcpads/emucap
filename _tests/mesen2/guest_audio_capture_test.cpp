// Compile with the patched native Core directory on the include path.
#include "Debugger/GuestAudioCapture.h"
#include <cassert>

int main()
{
    GuestAudioCapture sink;
    GuestAudioCapture replacement;
    assert(sink.Epoch() != replacement.Epoch());
    using Outcome = GuestAudioCapture::Outcome;
    std::string pcm;
    sink.Observe(123, 456, 32000); // Samples before admission are excluded.
    assert(!sink.Begin(0, 32000));
    assert(!sink.Begin(GuestAudioCapture::MaxFrames + 1, 32000));
    assert(sink.Begin(2, 32000));
    assert(!sink.Begin(1, 32000));
    assert(!sink.Read(0, 0, pcm));
    sink.Observe(-1, 0x1234, 32000);
    sink.Observe(0, 0, 32000); // Silence occupies a full stereo sample.
    sink.Stop();
    assert(sink.State() == Outcome::Stopped);
    assert(sink.Start() == 1 && sink.End() == 3);
    assert(sink.Read(0, 2, pcm));
    assert(pcm == std::string("\xff\xff\x34\x12\0\0\0\0", 8));
    assert(!sink.Read(3, 0, pcm));
    assert(!sink.Read(0, 4097, pcm));
    sink.Observe(999, 999, 32000);
    assert(sink.End() == 3); // Export cursor is sealed.
    sink.Discard();
    assert(sink.Begin(1, 32000));
    sink.Observe(1, 2, 32000);
    sink.Observe(3, 4, 32000);
    sink.Stop();
    assert(sink.State() == Outcome::Budget && sink.Frames() == 1);
    sink.Discard();
    assert(sink.Begin(2, 32000));
    sink.Observe(1, 2, 32000);
    sink.Discontinue();
    sink.Observe(3, 4, 32000);
    assert(sink.State() == Outcome::Discontinuity && sink.Frames() == 1);
    assert(sink.Generation() != sink.StartGeneration());
    sink.Discard();
    assert(sink.Begin(2, 32000));
    sink.Observe(1, 2, 32040);
    assert(sink.State() == Outcome::RateChanged && sink.Frames() == 0);
    sink.Discard();
    assert(sink.Begin(1, 32040)); // Reuse after terminal failures.
    sink.Observe(0, 0, 32040);
    sink.Stop();
    assert(sink.Read(0, 1, pcm) && pcm == std::string(4, '\0'));
}
