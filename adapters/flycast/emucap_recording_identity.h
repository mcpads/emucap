#pragma once
#include <cstdlib>
#include <memory>
extern "C" {
void *emucap_sha256_create();
void emucap_sha256_update(void *, const void *, size_t);
void emucap_sha256_final(void *, unsigned char *);
}
#include "deps/json/json.hpp"
#include <array>
#include <fstream>
#include <string>

namespace flycast_recording {
inline std::string hex_digest(void *sha) {
  static constexpr char digits[] = "0123456789abcdef";
  std::array<uint8_t, 32> bytes;
  emucap_sha256_final(sha, bytes.data());
  std::string digest;
  for (auto b : bytes) {
    digest += digits[b >> 4];
    digest += digits[b & 15];
  }
  return digest;
}
inline std::string sha256(const void *data, size_t bytes) {
  std::unique_ptr<void, decltype(&std::free)> sha(emucap_sha256_create(), &std::free);
  if (!sha)
    throw std::bad_alloc();
  emucap_sha256_update(sha.get(), data, bytes);
  return hex_digest(sha.get());
}
template <class Poll> bool file_matches(const std::string &path, const nlohmann::json &identity, Poll poll) {
  std::ifstream file(path, std::ios::binary);
  if (!file)
    return false;
  std::unique_ptr<void, decltype(&std::free)> sha(emucap_sha256_create(), &std::free);
  if (!sha)
    throw std::bad_alloc();
  std::array<char, 65536> buffer;
  uint64_t bytes = 0;
  while (file.read(buffer.data(), buffer.size()) || file.gcount()) {
    poll();
    bytes += file.gcount();
    emucap_sha256_update(sha.get(), buffer.data(), file.gcount());
  }
  return file.eof() && bytes == identity.at("bytes") && hex_digest(sha.get()) == identity.at("sha256");
}
} // namespace flycast_recording
