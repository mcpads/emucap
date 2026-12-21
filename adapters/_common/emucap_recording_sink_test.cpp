#include "emucap_recording_sink.h"

#include <cassert>
#include <chrono>
#include <cstdio>
#include <string>
#include <thread>

#ifdef _WIN32
#include <winsock2.h>
#include <ws2tcpip.h>
using Socket = SOCKET;
using AddressLength = int;
constexpr Socket invalid = INVALID_SOCKET;
static void close_socket(Socket socket) { closesocket(socket); }
#else
#include <arpa/inet.h>
#include <sys/socket.h>
#include <unistd.h>
using Socket = int;
using AddressLength = socklen_t;
constexpr Socket invalid = -1;
static void close_socket(Socket socket) { close(socket); }
#endif

namespace {
using Clock = std::chrono::steady_clock;

struct Listener {
  Socket socket = ::socket(AF_INET, SOCK_STREAM, 0);
  std::string endpoint;

  Listener() {
    assert(socket != invalid);
    sockaddr_in address{};
    address.sin_family = AF_INET;
    address.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    assert(::bind(socket, reinterpret_cast<sockaddr*>(&address), sizeof(address)) == 0);
    assert(::listen(socket, 1) == 0);
    AddressLength size = sizeof(address);
    assert(::getsockname(socket, reinterpret_cast<sockaddr*>(&address), &size) == 0);
    endpoint = "127.0.0.1:" + std::to_string(ntohs(address.sin_port));
  }

  ~Listener() { close_socket(socket); }
};

const std::string token(32, 'a');
const std::string capture = "test-recording";
const std::string greeting =
    "{\"token\":\"" + token + "\",\"capture_id\":\"" + capture + "\"}\n";

std::string row(int ordinal) {
  return std::to_string(ordinal) + ":" + std::string(900, 'x') + "\n";
}

void slow_reader_receives_each_record_once() {
  Listener listener;
  std::string error;
  auto sink = emucap_open_recording_sink(listener.endpoint, token, capture, 15000, error);
  assert(sink && error.empty());
  const Socket peer = ::accept(listener.socket, nullptr, nullptr);
  assert(peer != invalid);
  std::string received;
  std::thread reader([&] {
    // Exceed multiple 100 ms send timeouts used by older Windows builds.
    std::this_thread::sleep_for(std::chrono::milliseconds(450));
    char buffer[32768];
    for (;;) {
      const int n = static_cast<int>(::recv(peer, buffer, sizeof(buffer), 0));
      assert(n >= 0);
      if (n == 0) break;
      received.append(buffer, static_cast<std::size_t>(n));
    }
    close_socket(peer);
  });
  std::string expected = greeting;
  for (int i = 0; i < 16384; ++i) {
    const std::string event = row(i);
    expected += event;
    assert(sink->write(event.data(), event.size(), error) ==
           static_cast<std::int64_t>(event.size()));
  }
  assert(sink->close(error) && error.empty());
  reader.join();
  if (received != expected) {
    std::fprintf(stderr, "Expected %zu bytes, received %zu\n", expected.size(), received.size());
  }
  assert(received == expected);
}

void stalled_reader_cannot_extend_the_deadline() {
  Listener listener;
  std::string error;
  auto sink = emucap_open_recording_sink(listener.endpoint, token, capture, 200, error);
  assert(sink);
  const Socket peer = ::accept(listener.socket, nullptr, nullptr);
  assert(peer != invalid);
  const auto start = Clock::now();
  const std::string block(65536, 'a');
  for (unsigned i = 0; i < 1024 && error.empty(); ++i)
    sink->write(block.data(), block.size(), error);
  assert(error == "host deadline exceeded");
  assert(Clock::now() - start < std::chrono::seconds(3));
  assert(sink->close(error));
  close_socket(peer);
}
}  // namespace

int main() {
#ifdef _WIN32
  WSADATA wsa{};
  assert(WSAStartup(MAKEWORD(2, 2), &wsa) == 0);
#endif
  slow_reader_receives_each_record_once();
  stalled_reader_cannot_extend_the_deadline();
#ifdef _WIN32
  WSACleanup();
#endif
}
