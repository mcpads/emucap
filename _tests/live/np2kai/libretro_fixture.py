"""Native frontend callbacks for the generated PC-98 disk fixtures."""
import ctypes as C
import os

class Game(C.Structure):
    _fields_ = [('path',C.c_char_p),('data',C.c_void_p),('size',C.c_size_t),('meta',C.c_char_p)]


class Variable(C.Structure):
    _fields_ = [('key',C.c_char_p),('value',C.c_char_p)]


def open_game(core_path, system, out, disk, fixed_rtc=False):
    so = C.CDLL(str(core_path))
    callbacks = []
    options = {}
    paths = {9:os.fsencode(system),31:os.fsencode(out)}
    def environment(command, ptr):
        if command in paths:
            C.cast(ptr,C.POINTER(C.c_char_p))[0] = paths[command]
            return True
        if command == 16:
            entries = C.cast(ptr,C.POINTER(Variable))
            i = 0
            while entries[i].key:
                values = entries[i].value.split(b'; ',1)
                if len(values) == 2:
                    options[entries[i].key] = values[1].split(b'|')[0]
                i += 1
            return True
        if command == 15:
            var = C.cast(ptr,C.POINTER(Variable))[0]
            var.value = options.get(var.key)
            return var.value is not None
        if command == 17:
            C.cast(ptr,C.POINTER(C.c_bool))[0] = False
            return True
        return command in (10,11,13,18,32,35,37)
    def install(name, typ, *signature, fn):
        entry = C.CFUNCTYPE(typ,*signature)(fn)
        callbacks.append(entry)
        getattr(so,'retro_set_'+name)(entry)
    install('environment',C.c_bool,C.c_uint,C.c_void_p,fn=environment)
    video = []
    install('video_refresh',None,C.c_void_p,C.c_uint,C.c_uint,C.c_size_t,fn=lambda *a:video.append(a[1:3]))
    install('audio_sample',None,C.c_int16,C.c_int16,fn=lambda *a:None)
    install('audio_sample_batch',C.c_size_t,C.c_void_p,C.c_size_t,fn=lambda ptr,count:count)
    install('input_poll',None,fn=lambda:None)
    install('input_state',C.c_int16,C.c_uint,C.c_uint,C.c_uint,C.c_uint,fn=lambda *a:0)
    so.retro_init()
    if fixed_rtc:
        assert so.emucap_np2_fixed_rtc_configure() == 1
    assert so.retro_load_game(C.byref(Game(os.fsencode(disk),None,0,None)))
    return so, callbacks, video
