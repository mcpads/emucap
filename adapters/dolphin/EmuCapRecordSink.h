// SPDX-License-Identifier: GPL-2.0-or-later
#pragma once

#include <algorithm>
#include <charconv>
#include <cstdint>
#include <string>
#include <string_view>

#ifdef _WIN32
#include <winsock2.h>
#include <ws2tcpip.h>
#else
#include <arpa/inet.h>
#include <cerrno>
#include <fcntl.h>
#include <poll.h>
#include <sys/socket.h>
#include <unistd.h>
#endif

namespace EmuCap::Recording
{
// Implements the same loopback token/capture handshake as the Mednafen/Flycast archive sink.
// Native control cancellation must also interrupt a blocked connect/write.
class Sink
{
#ifdef _WIN32
  using Handle = SOCKET;
  static constexpr Handle Invalid = INVALID_SOCKET;
#else
  using Handle = int;
  static constexpr Handle Invalid = -1;
#endif
  Handle fd = Invalid;

  static bool Pending()
  {
#ifdef _WIN32
    const int e = WSAGetLastError();
    return e == WSAEINTR || e == WSAEINPROGRESS || e == WSAEWOULDBLOCK;
#else
    return errno == EINTR || errno == EINPROGRESS || errno == EAGAIN || errno == EWOULDBLOCK;
#endif
  }

  template <class Stop> bool Writable(const Stop& stop)
  {
    while (!stop())
    {
#ifdef _WIN32
      WSAPOLLFD p{fd, POLLWRNORM, 0};
      int rc = WSAPoll(&p, 1, 20);
#else
      pollfd p{fd, POLLOUT, 0};
      int rc = poll(&p, 1, 20);
#endif
      if (rc > 0)
        return (p.revents & (POLLERR | POLLHUP | POLLNVAL)) == 0;
      if (rc < 0 && !Pending())
        return false;
    }
    return false;
  }

public:
  Sink() = default;
  Sink(const Sink&) = delete;
  Sink& operator=(const Sink&) = delete;
  ~Sink() { Close(); }

  static bool Endpoint(std::string_view endpoint, std::string_view token, uint16_t& port)
  {
    constexpr std::string_view prefix = "127.0.0.1:";
    if (!endpoint.starts_with(prefix) || token.size() < 16 || token.size() > 128 ||
        token.find_first_not_of(
            "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_.~") !=
            std::string_view::npos)
      return false;
    auto digits = endpoint.substr(prefix.size());
    auto [ptr, ec] = std::from_chars(digits.data(), digits.data() + digits.size(), port);
    return ec == std::errc{} && ptr == digits.data() + digits.size() && port != 0;
  }

  template <class Stop>
  bool Open(const std::string& endpoint, const std::string& token, const std::string& capture,
            const Stop& stop)
  {
    uint16_t port = 0;
    if (fd != Invalid || !Endpoint(endpoint, token, port) || stop())
      return false;
    fd = socket(AF_INET, SOCK_STREAM, 0);
    if (fd == Invalid)
      return false;
#ifdef _WIN32
    u_long on = 1;
    if (ioctlsocket(fd, FIONBIO, &on) != 0)
      return false;
#else
    const int flags = fcntl(fd, F_GETFL, 0);
    if (flags < 0 || fcntl(fd, F_SETFL, flags | O_NONBLOCK) < 0)
      return false;
#ifdef SO_NOSIGPIPE
    int on = 1;
    if (setsockopt(fd, SOL_SOCKET, SO_NOSIGPIPE, &on, sizeof(on)) != 0)
      return false;
#endif
#endif
    sockaddr_in addr{};
    addr.sin_family = AF_INET;
    addr.sin_port = htons(port);
    addr.sin_addr.s_addr = htonl(INADDR_LOOPBACK);
    if (connect(fd, reinterpret_cast<sockaddr*>(&addr), sizeof(addr)) != 0)
    {
      if (!Pending() || !Writable(stop))
        return false;
      int error = 0;
#ifdef _WIN32
      int len = sizeof(error);
      if (getsockopt(fd, SOL_SOCKET, SO_ERROR, reinterpret_cast<char*>(&error), &len) != 0 || error)
#else
      socklen_t len = sizeof(error);
      if (getsockopt(fd, SOL_SOCKET, SO_ERROR, &error, &len) != 0 || error)
#endif
        return false;
    }
    const auto auth = "{\"token\":\"" + token + "\",\"capture_id\":\"" + capture + "\"}\n";
    return Write(auth, stop) == auth.size();
  }

  template <class Stop> size_t Write(std::string_view data, const Stop& stop)
  {
    size_t sent = 0;
    while (sent < data.size() && !stop())
    {
#ifdef MSG_NOSIGNAL
      constexpr int flags = MSG_NOSIGNAL;
#else
      constexpr int flags = 0;
#endif
      const auto n =
          send(fd, data.data() + sent,
               static_cast<int>(std::min<size_t>(data.size() - sent, 1024 * 1024)), flags);
      if (n > 0)
        sent += static_cast<size_t>(n);
      else if (n == 0 || !Pending() || !Writable(stop))
        break;
    }
    return sent;
  }

  bool Close()
  {
    if (fd == Invalid)
      return true;
    const Handle owned = fd;
    fd = Invalid;
#ifdef _WIN32
    return closesocket(owned) == 0;
#else
    return close(owned) == 0;
#endif
  }
};
} // namespace EmuCap::Recording
