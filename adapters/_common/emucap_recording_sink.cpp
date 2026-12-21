#include "emucap_recording_sink.h"

#include <cctype>
#include <cerrno>
#include <chrono>
#include <cstdlib>
#include <cstring>

#ifdef _WIN32
#include <winsock2.h>
#include <ws2tcpip.h>
using RecordingSocket = SOCKET;
constexpr RecordingSocket invalid_socket = INVALID_SOCKET;
static inline int recording_close_socket(RecordingSocket socket) {
  return ::closesocket(socket);
}
#else
#include <arpa/inet.h>
#include <netinet/in.h>
#include <sys/socket.h>
#include <unistd.h>
using RecordingSocket = int;
constexpr RecordingSocket invalid_socket = -1;
static inline int recording_close_socket(RecordingSocket socket) { return ::close(socket); }
#endif

namespace {

class SocketRecordingSink : public EmucapRecordingSink {
 public:
  SocketRecordingSink(RecordingSocket socket, std::uint64_t max_host_ms)
      : socket_(socket), deadline_(std::chrono::steady_clock::now() +
                                  std::chrono::milliseconds(max_host_ms)) {}
  ~SocketRecordingSink() override {
    if (socket_ != invalid_socket) recording_close_socket(socket_);
  }

  std::int64_t write(const char* data, std::size_t size, std::string& error) override {
#ifdef MSG_NOSIGNAL
    const int flags = MSG_NOSIGNAL;
#else
    const int flags = 0;
#endif
    std::size_t sent = 0;
    while (sent < size && std::chrono::steady_clock::now() < deadline_) {
      const int n = ::send(socket_, data + sent, static_cast<int>(size - sent), flags);
      if (n > 0) {
        sent += static_cast<std::size_t>(n);
        continue;
      }
      if (n == 0) { error = "sink closed"; break; }
#ifdef _WIN32
      const int code = ::WSAGetLastError();
      // A timed-out blocking Winsock send has an indeterminate delivery
      // state. Only retry bytes that a nonblocking send did not accept.
      if (code == WSAEWOULDBLOCK) {
        const auto now = std::chrono::steady_clock::now();
        if (now >= deadline_) break;
        const auto left = std::chrono::duration_cast<std::chrono::milliseconds>(deadline_ - now);
        const int wait_ms = left.count() >= 100 ? 100 : static_cast<int>(left.count()) + 1;
        WSAPOLLFD poll_fd = {socket_, POLLWRNORM, 0};
        const int ready = ::WSAPoll(&poll_fd, 1, wait_ms);
        if (ready == SOCKET_ERROR) {
          error = "sink poll failed: winsock " + std::to_string(::WSAGetLastError());
          break;
        }
        if (poll_fd.revents & (POLLERR | POLLHUP | POLLNVAL)) {
          error = "sink closed while waiting to write";
          break;
        }
        continue;
      }
      error = "winsock " + std::to_string(code);
#else
      if (errno == EINTR || errno == EAGAIN || errno == EWOULDBLOCK) continue;
      error = std::strerror(errno);
#endif
      break;
    }
    if (sent != size && error.empty()) error = "host deadline exceeded";
    return static_cast<std::int64_t>(sent);
  }

  bool close(std::string& error) override {
    if (socket_ == invalid_socket) return true;
    const RecordingSocket socket = socket_;
    socket_ = invalid_socket;
    if (recording_close_socket(socket) != 0) {
      error = std::strerror(errno);
      return false;
    }
    return true;
  }

 private:
  RecordingSocket socket_;
  std::chrono::steady_clock::time_point deadline_;
};

bool url_safe_token(const std::string& token) {
  if (token.size() < 16 || token.size() > 128) return false;
  for (const char value : token) {
    const unsigned char c = static_cast<unsigned char>(value);
    if (!(std::isalnum(c) || value == '-' || value == '_' || value == '.' || value == '~'))
      return false;
  }
  return true;
}

}  // namespace

std::unique_ptr<EmucapRecordingSink> emucap_open_recording_sink(
    const std::string& endpoint,
    const std::string& token,
    const std::string& capture_id,
    std::uint64_t max_host_ms, std::string& error) {
  const std::string prefix = "127.0.0.1:";
  if (endpoint.compare(0, prefix.size(), prefix) != 0 || !url_safe_token(token)) {
    error = "sink endpoint or token is invalid";
    return std::unique_ptr<EmucapRecordingSink>();
  }
  char* end = nullptr;
  const long port = std::strtol(endpoint.c_str() + prefix.size(), &end, 10);
  if (!end || *end != '\0' || port < 1 || port > 65535) {
    error = "sink endpoint port is invalid";
    return std::unique_ptr<EmucapRecordingSink>();
  }

  const RecordingSocket socket = ::socket(AF_INET, SOCK_STREAM, 0);
  if (socket == invalid_socket) {
    error = "sink socket creation failed";
    return std::unique_ptr<EmucapRecordingSink>();
  }
#ifdef SO_NOSIGPIPE
  {
    const int one = 1;
    setsockopt(socket, SOL_SOCKET, SO_NOSIGPIPE, &one, sizeof(one));
  }
#endif
#ifndef _WIN32
  {
    struct timeval timeout;
    timeout.tv_sec = 0;
    timeout.tv_usec = 100000;
    setsockopt(socket, SOL_SOCKET, SO_SNDTIMEO, &timeout, sizeof(timeout));
  }
#endif
  struct sockaddr_in address;
  std::memset(&address, 0, sizeof(address));
  address.sin_family = AF_INET;
  address.sin_port = htons(static_cast<unsigned short>(port));
  inet_pton(AF_INET, "127.0.0.1", &address.sin_addr);
  if (::connect(socket, reinterpret_cast<struct sockaddr*>(&address), sizeof(address)) != 0) {
    error = "sink connection failed";
    recording_close_socket(socket);
    return std::unique_ptr<EmucapRecordingSink>();
  }

#ifdef _WIN32
  u_long nonblocking = 1;
  if (::ioctlsocket(socket, FIONBIO, &nonblocking) != 0) {
    error = "failed to configure nonblocking recording socket";
    recording_close_socket(socket);
    return std::unique_ptr<EmucapRecordingSink>();
  }
#endif
  std::unique_ptr<EmucapRecordingSink> sink(new SocketRecordingSink(socket, max_host_ms));
  const std::string handshake =
      "{\"token\":\"" + token + "\",\"capture_id\":\"" + capture_id + "\"}\n";
  std::string write_error;
  if (sink->write(handshake.data(), handshake.size(), write_error) !=
      static_cast<std::int64_t>(handshake.size())) {
    error = "sink authentication write failed: " + write_error;
    return std::unique_ptr<EmucapRecordingSink>();
  }
  return sink;
}
