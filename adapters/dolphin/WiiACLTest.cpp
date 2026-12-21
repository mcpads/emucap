// SPDX-License-Identifier: GPL-2.0-or-later
#include "Core/EmuCapWiiACL.h"

#include <algorithm>
#include <cassert>

using namespace EmuCap::WiiACL;
int main()
{
  std::array<Byte,27> buffer{};
  for (unsigned id=0; id<=255; ++id)
  {
    unsigned n=ReportSize(id);
    const bool allowed=(id>=0x30 && id<=0x37) || id==0x3e || id==0x3f;
    assert(bool(n)==allowed);
    if (!n) continue;
    auto acl=std::span(buffer).first(n+6);
    Put(acl.first(2),n+2);
    Put(acl.subspan(2,2),0x1234);
    acl[4]=0xa1;
    acl[5]=static_cast<Byte>(id);
    Tag tag{Role::Remote1,acl[5],0x1234,0x8765432100ULL,0xfedcba98,2};
    assert(Matches(tag,Remote1Handle,acl));
    assert(!Matches(tag,0x101,acl));
    assert(!Matches(tag,Remote1Handle,acl.first(acl.size()-1)));
    auto packed=Encode(tag);
    assert(packed[0]==1 && packed[2]==0x34 && packed[3]==0x12);
    assert(packed[4]==0 && packed[5]==0x21 && packed[8]==0x87);
    auto restored=Decode(packed);
    assert(restored && restored->inherited);
    tag.inherited=true;
    assert(*restored==tag);
    packed[0]=0;
    assert(!Decode(packed));
  }
  assert(!Decode(Encode({Role::Unknown})));
  assert(Decode(Encode({}))==Tag{});
  for (unsigned word=0; word<65536; ++word)
  {
    const auto native=static_cast<std::uint16_t>(word);
    const auto result=ApplyButtons(native,0x0800);
    assert((result & Buttons)==0x0800 && (result & ~Buttons)==(native & ~Buttons));
  }
}
