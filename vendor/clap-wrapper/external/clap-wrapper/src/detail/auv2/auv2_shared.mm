
#include <clap/ext/gui.h>
#include <cstdint>
#include <iostream>

#include <Cocoa/Cocoa.h>

namespace free_audio::auv2_wrapper
{
bool auv2shared_mm_request_resize(const clap_window_t* win, uint32_t w, uint32_t h)
{
  if (!win) return false;

  auto* nsv = (NSView*)win;
  [nsv setFrame:NSMakeRect(0, 0, w, h)];

  // SpaceKidLabs patch: the view has the new size now, so say yes. Upstream said no after
  // resizing, so the editor kept its old size inside the smaller or larger window.
  return true;
}
}  // namespace free_audio::auv2_wrapper
