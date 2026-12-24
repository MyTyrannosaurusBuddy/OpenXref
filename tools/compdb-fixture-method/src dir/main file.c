#include "generated.h"

#ifndef PLATFORM_MODE
#error "PLATFORM_MODE missing"
#endif

int probe_value(void) {
  return GENERATED_VALUE + PLATFORM_MODE + MODE;
}
