// SPDX-License-Identifier: GPL-2.0-or-later
#include "EmuCapRecordWindow.h"
#include "../_common/emucap_instruction_block.h"

#include <atomic>
#include <cassert>
#include <future>
#include <sstream>
#include <thread>
#include <vector>

using namespace EmuCap::Recording;

namespace
{
class Receiver
{
public:
  Receiver()
  {
    listener = socket(AF_INET, SOCK_STREAM, 0);
    assert(listener >= 0);
    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    assert(bind(listener, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) == 0);
    assert(listen(listener, 1) == 0);
    socklen_t len = sizeof(addr);
    assert(getsockname(listener, reinterpret_cast<sockaddr*>(&addr), &len) == 0);
    endpoint = "127.0.0.1:" + std::to_string(ntohs(addr.sin_port));
  }

  std::vector<Json> Read()
  {
    int peer = accept(listener, nullptr, nullptr);
    assert(peer >= 0);
    std::string text;
    char buf[4096];
    ssize_t n;
    while ((n = recv(peer, buf, sizeof(buf), 0)) > 0)
      text.append(buf, n);
    assert(n == 0);
    close(peer);
    std::istringstream input(text);
    std::vector<Json> out;
    for (std::string line; std::getline(input, line);)
      out.push_back(Json::parse(line));
    return out;
  }
  ~Receiver() { close(listener); }
  int listener;
  std::string endpoint;
};

struct Block
{
  uint64_t ordinal, tick, rows;
  std::vector<uint8_t> data;
};
const std::string digest(64, 'a');
const std::string token(32, 'x');

Json Cap()
{
  Json classes = Json::array();
  for (const char* id : {"frame_boundary", "frame_completed", BlockClass, FenceClass})
    classes.push_back({{"id", id}, {"contract_sha256", digest}});
  return {{"revision", digest}, {"event_classes", classes}};
}
Json Request(const std::string& endpoint)
{
  return {{"capture_id", "test"},
          {"launch_id", "generation"},
          {"request_digest_sha256", digest},
          {"capability_revision", digest},
          {"origin", "next_frame_boundary"},
          {"frames", 2u},
          {"warmup_frames", 0u},
          {"event_filters", Json::array()},
          {"event_classes", Cap()["event_classes"]},
          {"content_identity", Json::object()},
          {"sink", {{"endpoint", endpoint}, {"token", token}}},
          {"limits",
           {{"max_frames", 2u},
            {"max_events", 100u},
            {"max_bytes", 100000u},
            {"max_line_bytes", 65536u},
            {"max_host_ms", 10000u},
            {"progress_interval_ms", 25u}}}};
}

void FieldTest(bool limit)
{
  Receiver server;
  Json req = Request(server.endpoint);
  if (limit)
    req["limits"]["max_events"] = 3u;
  Progress progress(7);
  Window win(req, Cap(), progress, [] { return false; }, Clock::now());
  assert(win.Error().empty());
  assert(progress.Snapshot("test", 0)["events"] == 0);
  auto read = std::async(std::launch::async, [&] { return server.Read(); });
  assert(win.Open({7, 15, 1, 100}));
  const std::vector<Block> empty;
  emucap::instruction_block::Encoder<237> encoder;
  std::array<uint32_t, 237> cells{};
  assert(encoder.append(15, 110, cells.data()));
  cells[0] = 4;
  assert(encoder.append(16, 111, cells.data()));
  const std::vector<Block> blocks = {{15, 110, 2, encoder.bytes()}};
  bool first = win.FinishField({8, 17, 1, 150}, blocks);
  assert(first == !limit);
  if (first)
    assert(win.FinishField({9, 17, 1, 200}, empty));
  const auto terminal = win.Terminal(true, true);
  const auto wire = read.get();
  assert(wire[0]["token"] == token && wire[0]["capture_id"] == "test");
  assert(wire.size() == terminal["events"].get<uint64_t>() + 1);
  assert(terminal["physical_bytes"] == terminal["bytes"]);
  for (size_t i = 1; i < wire.size(); i++)
    assert(wire[i]["sequence"] == i - 1);
  assert(wire[2]["class"] == FenceClass && wire[2]["payload"]["closing"] == false);
  assert(wire[3]["class"] == BlockClass && wire[3]["payload"]["rows"] == 2 &&
         wire[3]["frame"] == 7);
  assert(wire[3]["payload"]["block_hex"].get<std::string>().starts_with("45494231"));
  if (limit)
  {
    assert(terminal["reason"] == "event_limit_exceeded" && terminal["truncated"] == true);
    assert(terminal["dropped"] == 2 && terminal["f_end"] == 8 && terminal["integrity"] == "lossy");
  }
  else
  {
    assert(terminal["integrity"] == "complete" && terminal["frames"] == 2 &&
           terminal["dropped"] == 0);
    assert(wire[6]["class"] == FenceClass && wire[6]["payload"]["ordinal"] == 17 &&
           wire[6]["frame"] == 8 && wire[6]["clock"]["tick"] == 200);
    assert(wire[7]["class"] == "frame_completed" && wire[7]["frame"] == 8);
  }
}

void SavedFirstDispatch(bool change_last_cell)
{
  Receiver server;
  Json cap = Cap();
  cap["event_classes"][3]["id"] = SaveFence;
  Json req = Request(server.endpoint);
  req["event_classes"] = cap["event_classes"];
  req["origin"] = "external_save_alignment";
  req["frames"] = req["limits"]["max_frames"] = 1u;
  req["save_start"] = {{"path", "calibrated.sav"}, {"sha256", digest}, {"bytes", 4096u},
                       {"alignment_frames", 0u}, {"alignment", {
                         {"system", "gamecube"}, {"content_sha256", digest},
                         {"firmware_manifest_sha256", digest}, {"runtime_components_sha256", digest},
                         {"emulator_build", digest}, {"emulator_patchset_sha256", digest},
                         {"state_sha256", digest}, {"saved_frame", 7u}, {"opening_tick", 100u},
                         {"first_tick", 110u}, {"first_cells_le", std::string(1896, '0')}}}};
  Progress progress(0);
  Window win(req, cap, progress, [] { return false; }, Clock::now());
  assert(win.AtSave() && win.Error().empty());
  auto read = std::async(std::launch::async, [&] { return server.Read(); });
  assert(win.Open({7, 0, 2, 100}));
  emucap::instruction_block::Encoder<237> encoder;
  std::array<uint32_t, 237> cells{};
  if (change_last_cell)
    cells.back() = 0x80000000;
  assert(encoder.append(0, 110, cells.data()));
  const std::vector<Block> blocks = {{0, 110, 1, encoder.bytes()}};
  assert(win.FinishField({8, 1, 2, 200}, blocks) == !change_last_cell);
  auto terminal = win.Terminal(true, true);
  auto wire = read.get();
  assert(wire[2]["class"] == SaveFence && wire[2]["payload"]["save_sha256"] == digest);
  if (!change_last_cell)
    assert(terminal["integrity"] == "complete" && wire[4]["payload"]["closing"] == true);
  else
    assert(terminal["integrity"] != "complete");
}

void SIWindow(bool change_selector, bool short_archive)
{
  Receiver server;
  Json cap=Cap();
  for (const char* name : {SIEvent, SIFence})
    cap["event_classes"].push_back({{"id",name},{"contract_sha256",digest}});
  auto req=Request(server.endpoint);
  req["event_classes"]=cap["event_classes"];
  req["frames"]=req["limits"]["max_frames"]=1u;
  req["poll_replay"]={{"format","gc_si_pad0_replay_v1"},{"entries", Json::array({
      {{"selector",0u},{"controller_word",0x100u}},
      {{"selector",1u},{"controller_word",0u}}})}};
  Progress progress(7);
  Window win(req,cap,progress,[]{return false;},Clock::now());
  assert(win.Error().empty() && win.WithSI());
  uint32_t hi=0xf0017f80, applied=hi, supplied=0;
  assert(!win.ApplyPublication(1,hi,&applied,&supplied));
  assert(win.ApplyPublication(0,hi,&applied,&supplied));
  assert(applied==((hi & ~0x1f7f0000u)|0x01000000u) && supplied==0x100);
  auto read=std::async(std::launch::async,[&]{return server.Read();});
  assert(win.Open({7,15,1,100}));
  SIField pad{{2,1},{3,static_cast<uint64_t>(short_archive?1:2)},{}};
  pad.publications.push_back({3,15,110,0,hi,22,applied,supplied,true});
  if (!short_archive)
  {
    assert(win.ApplyPublication(1,hi,&applied,&supplied));
    pad.publications.push_back({4,static_cast<uint64_t>(change_selector?20:16),125,1,hi,22,applied,supplied,true});
  }
  emucap::instruction_block::Encoder<237> encoder;
  std::array<uint32_t,237> cells{};
  assert(encoder.append(15,111,cells.data()));
  const std::vector<Block> blocks={{15,111,1,encoder.bytes()}};
  const bool good=!short_archive && !change_selector;
  assert(win.FinishField({8,16,1,200},blocks,nullptr,&pad)==good);
  auto terminal=win.Terminal(true,true);
  auto wire=read.get();
  if (good)
  {
    assert(terminal["integrity"]=="complete");
    assert(wire[3]["class"]==SIFence && wire[3]["payload"]["ordinal"]==3);
    assert(wire[4]["class"]==SIEvent && wire[4]["payload"]["next_cpu_ordinal"]==15);
    assert(wire[5]["class"]==BlockClass && wire[6]["class"]==SIEvent);
    assert(wire[7]["class"]==SIFence && wire[7]["payload"]["ordinal"]==5);
    assert(wire[8]["class"]==FenceClass);
  }
  else assert(terminal["integrity"]!="complete");
}

void BadInputs()
{
  Progress p(90);
  for (int scenario = 0; scenario < 7; scenario++)
  {
    Json req = Request("127.0.0.1:1");
    switch (scenario)
    {
    case 0:
      req["frames"] = -1;
      break;
    case 1:
      req["limits"]["max_host_ms"] = 120001u;
      break;
    case 2:
      req["event_classes"].erase(2);
      break;
    case 3:
      req["event_classes"].push_back(req["event_classes"][0]);
      break;
    case 4:
      req["sink"]["endpoint"] = "other:123";
      break;
    case 5:
      req["event_classes"][0]["contract_sha256"] = std::string(64, 'b');
      break;
    case 6:
      req["input_movie"] = Json::object();
      break;
    }
    Window w(req, Cap(), p, [] { return false; }, Clock::now());
    assert(!w.Error().empty());
  }
  Window w(Request("127.0.0.1:1"), Cap(), p, [] { return true; }, Clock::now());
  assert(w.Stopped() && w.Error() == "recording_aborted");
  const auto terminal = w.Terminal(true, true);
  assert(terminal["f_start"] == 90 && terminal["dropped"] == 0 &&
         terminal["cleanup"]["sink"] == "not_acquired");
}

void CancelStalledSink()
{
  Receiver server;
  Sink sink;
  std::atomic<bool> cancel = false;
  auto stopped = [&] { return cancel.load(); };
  assert(sink.Open(server.endpoint, token, "test", stopped));
  int peer = accept(server.listener, nullptr, nullptr);
  assert(peer >= 0);
  auto send = std::async(std::launch::async,
                         [&]
                         {
                           const std::string payload(32 * 1024 * 1024, 'x');
                           return sink.Write(payload, stopped);
                         });
  assert(send.wait_for(std::chrono::milliseconds(100)) == std::future_status::timeout);
  cancel = true;
  assert(send.wait_for(std::chrono::seconds(1)) == std::future_status::ready);
  assert(send.get() < 32 * 1024 * 1024 && sink.Close());
  close(peer);
}
} // namespace
int main()
{
  SIWindow(false,false);
  SIWindow(true,false);
  SIWindow(false,true);
  SavedFirstDispatch(true);
  SavedFirstDispatch(false);
  BadInputs();
  FieldTest(false);
  FieldTest(true);
  CancelStalledSink();
}
