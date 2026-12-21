"""Copy a verified recording for a mutation test without losing its private layout."""

from contextlib import contextmanager
import os
from pathlib import Path
import shutil


def _copy_windows_dacl(source, target):
    """Preserve the publisher's protected, owner-only ACL on the new object."""
    import ctypes as c
    from ctypes import wintypes as w

    security = c.WinDLL("advapi32")
    get_acl = security.GetNamedSecurityInfoW
    get_acl.argtypes = (w.LPWSTR, w.DWORD, w.DWORD, c.c_void_p, c.c_void_p,
                        c.POINTER(c.c_void_p), c.c_void_p, c.POINTER(c.c_void_p))
    get_acl.restype = w.DWORD
    set_acl = security.SetNamedSecurityInfoW
    set_acl.argtypes = (w.LPWSTR, w.DWORD, w.DWORD, c.c_void_p,
                        c.c_void_p, c.c_void_p, c.c_void_p)
    set_acl.restype = w.DWORD
    free = c.WinDLL("kernel32").LocalFree
    free.argtypes = (c.c_void_p,)
    free.restype = c.c_void_p

    file_object, dacl_info, protected = 1, 4, 0x80000000
    descriptor, acl = c.c_void_p(), c.c_void_p()
    error = get_acl(str(source), file_object, dacl_info, None, None,
                    c.byref(acl), None, c.byref(descriptor))
    if error:
        raise c.WinError(error)
    try:
        if not acl.value:
            raise PermissionError(f"missing recording DACL on {source}")
        error = set_acl(str(target), file_object, dacl_info | protected,
                        None, None, acl, None)
        if error:
            raise c.WinError(error)
    finally:
        free(descriptor)


@contextmanager
def rewrite_member(path):
    """Publish a test mutation with the original member's protection."""
    replacement = path.with_suffix(".tmp")
    replacement.touch(mode=0o600, exist_ok=False)
    try:
        if os.name == "nt":
            _copy_windows_dacl(path, replacement)
        with replacement.open("wb") as target:
            yield target
        replacement.chmod(path.stat().st_mode & 0o777)
        replacement.replace(path)
    finally:
        replacement.unlink(missing_ok=True)


def copy_recording(source, target):
    """Copy an existing test recording to an unused directory.

    shutil copies Unix modes, but Windows children normally receive an inherited
    ACL. Such copies fail the layout check before the intended mutation is read.
    Protect the new root before placing any recording bytes inside it.
    """
    source, target = Path(source), Path(target)
    if os.name != "nt":
        return shutil.copytree(source, target)
    target.mkdir(parents=True)
    _copy_windows_dacl(source, target)
    shutil.copytree(source, target, dirs_exist_ok=True)
    for member in target.rglob("*"):
        _copy_windows_dacl(source / member.relative_to(target), member)
    return target
