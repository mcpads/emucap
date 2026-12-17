#!/usr/bin/env python3
"""Exercise the native WebSocket state handler's completion postcondition.

Pass SaveStateSubscriber.cpp from the patched tree. The fake queue can also
hold a callback beyond the native deadline to check a late completion.
"""

import argparse
from pathlib import Path
import subprocess
import tempfile


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    args = parser.parse_args()
    source = args.source.read_text()
    source = source[source.index("namespace {"):source.index("}  // namespace") + len("}  // namespace")]
    support = r'''
#include <cassert>
#include <chrono>
#include <condition_variable>
#include <functional>
#include <map>
#include <memory>
#include <mutex>
#include <string>
#include <string_view>
#include <thread>
enum { CORE_RUNNING_CPU, CORE_STEPPING_CPU, CORE_STEPPING_GE };
static int coreState, resumes, operations;
static bool parked = true;
static int parkChecks = 0;
static bool Core_EmucapMemoryParked() { ++parkChecks; return parked && coreState == CORE_STEPPING_CPU; }
enum class BreakReason { SavestateLoad, SavestateSave };
enum class BootState { Complete };
static BootState PSP_GetBootState() { return BootState::Complete; }
static void Core_Break(BreakReason, int) { if (coreState == CORE_RUNNING_CPU) coreState = CORE_STEPPING_CPU; }
static void Core_Resume() { ++resumes; coreState = CORE_RUNNING_CPU; }
struct Path { explicit Path(const std::string &) {} };
struct JsonWriter {
  std::map<std::string, std::string> fields;
  void writeString(const char *key, const std::string &value) { fields[key] = value; }
};
struct DebuggerRequest {
  bool failed = false, responded = false;
  JsonWriter json;
  std::string error;
  void Fail(const std::string &message) { failed = true; error = message; }
  bool ParamString(const char *, std::string *out) { *out = "checkpoint.ppst"; return true; }
  JsonWriter &Respond() { responded = true; return json; }
};
namespace SaveState {
enum class Status { FAILURE, SUCCESS };
using Callback = std::function<void(Status, std::string_view, std::string_view)>;
static Status result = Status::SUCCESS;
static std::string message;
static bool delay = false;
static Callback pending;
static void Save(const Path &, int, Callback callback) {
  ++operations;
  if (delay) pending = callback;
  else callback(result, message, "");
}
static void Load(const Path &, int, Callback callback) { ++operations; callback(result, message, ""); }
}
'''
    checks = r'''
int main() {
  coreState = CORE_STEPPING_CPU; parked = false;
  assert(!WaitForLoadedMemoryPark(std::chrono::steady_clock::now()));
  parked = true;
  assert(WaitForLoadedMemoryPark(std::chrono::steady_clock::now()));
  for (int initial : {CORE_RUNNING_CPU, CORE_STEPPING_CPU}) {
    coreState = initial; resumes = 0;
    DebuggerRequest request;
    RunSaveStateOperation(request, false, BreakReason::SavestateLoad);
    assert(request.responded && !request.failed);
    assert(coreState == CORE_STEPPING_CPU && resumes == 0);
    assert(request.json.fields["state"] == "frozen");
  }
  coreState = CORE_RUNNING_CPU; resumes = 0;
  DebuggerRequest save;
  RunSaveStateOperation(save, true, BreakReason::SavestateSave);
  assert(save.responded && coreState == CORE_RUNNING_CPU && resumes == 1);
  coreState = CORE_STEPPING_CPU; resumes = 0; parkChecks = 0;
  DebuggerRequest frozenSave;
  RunSaveStateOperation(frozenSave, true, BreakReason::SavestateSave);
  assert(frozenSave.responded && coreState == CORE_STEPPING_CPU && resumes == 0 && parkChecks > 0);
  SaveState::result = SaveState::Status::FAILURE;
  coreState = CORE_RUNNING_CPU; resumes = 0;
  DebuggerRequest failure;
  RunSaveStateOperation(failure, false, BreakReason::SavestateLoad);
  assert(failure.failed && !failure.responded && resumes == 0);
  SaveState::message = "emucap state preflight rejected";
  parkChecks = 0;
  DebuggerRequest rejected;
  RunSaveStateOperation(rejected, false, BreakReason::SavestateLoad);
  assert(rejected.failed && !rejected.responded && rejected.error == SaveState::message);
  assert(parkChecks > 0 && coreState == CORE_STEPPING_CPU);

  // A partial apply must keep the stronger error even if the guest cannot park.
  SaveState::message = "emucap renderer apply unverified";
  parkChecks = 0; parked = false;
  DebuggerRequest partial;
  RunSaveStateOperation(partial, false, BreakReason::SavestateLoad);
  assert(partial.failed && !partial.responded && partial.error == SaveState::message);
  assert(parkChecks == 0 && resumes == 0);

  // The pending queue still owns a callback after the 15 second timeout.
  // Finishing it must never publish a success or resume the running guest.
  parked = true; coreState = CORE_RUNNING_CPU;
  SaveState::delay = true;
  DebuggerRequest timeout;
  RunSaveStateOperation(timeout, true, BreakReason::SavestateSave);
  assert(timeout.failed && !timeout.responded && timeout.error == "Timed out saving state");
  assert(coreState == CORE_STEPPING_CPU && resumes == 0 && SaveState::pending);
  SaveState::pending(SaveState::Status::SUCCESS, "", "");
  SaveState::pending = {};
  assert(coreState == CORE_STEPPING_CPU && resumes == 0 && !timeout.responded);
  coreState = CORE_STEPPING_GE; operations = 0;
  DebuggerRequest unsupported;
  RunSaveStateOperation(unsupported, false, BreakReason::SavestateLoad);
  assert(unsupported.failed && operations == 0);
}
'''
    with tempfile.TemporaryDirectory(prefix="ppsspp-state-completion-") as directory:
        path = Path(directory)
        (path / "test.cpp").write_text(support + source + checks)
        subprocess.run(["c++", "-std=c++17", "-pthread", str(path / "test.cpp"), "-o", str(path / "test")], check=True)
        subprocess.run([str(path / "test")], check=True, timeout=45)
    print("PPSSPP state completion cases passed")


if __name__ == "__main__":
    main()
