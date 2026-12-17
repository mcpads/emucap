#pragma once

#include <cstddef>
#include <cstdint>
#include <memory>
#include <string>

// Authenticated, bounded loopback transport shared by Flycast and Mednafen.
class EmucapRecordingSink {
 public:
  virtual ~EmucapRecordingSink() {}
  virtual std::int64_t write(const char* data, std::size_t size, std::string& error) = 0;
  virtual bool close(std::string& error) = 0;
};

std::unique_ptr<EmucapRecordingSink> emucap_open_recording_sink(
    const std::string& endpoint,
    const std::string& token,
    const std::string& capture_id,
    std::uint64_t max_host_ms, std::string& error);
