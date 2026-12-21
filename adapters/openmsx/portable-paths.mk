# Read after SDL's and Tcl's generated Makefiles on MSYS2.
override CFLAGS += "-ffile-prefix-map=$(EMUCAP_OPENMSX_SOURCE)=openmsx"

# Only the Tcl configuration query object needs portable values. The install
# recipes must keep the absolute output paths computed by the upstream build.
tclPkgConfig.$(OBJEXT): LIB_INSTALL_DIR_NATIVE := lib
tclPkgConfig.$(OBJEXT): BIN_INSTALL_DIR_NATIVE := bin
tclPkgConfig.$(OBJEXT): SCRIPT_INSTALL_DIR_NATIVE := lib/tcl$(VERSION)
tclPkgConfig.$(OBJEXT): INCLUDE_INSTALL_DIR_NATIVE := include
tclPkgConfig.$(OBJEXT): MAN_INSTALL_DIR_NATIVE := man
tclPkgConfig.$(OBJEXT): libdir_native := lib
tclPkgConfig.$(OBJEXT): bindir_native := bin
tclPkgConfig.$(OBJEXT): TCL_LIBRARY_NATIVE := lib/tcl$(VERSION)
tclPkgConfig.$(OBJEXT): includedir_native := include
tclPkgConfig.$(OBJEXT): mandir_native := man
