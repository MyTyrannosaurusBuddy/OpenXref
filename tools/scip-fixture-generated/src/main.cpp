#include "generated_config.h"

int use_generated() {
  return generated_value() + GENERATED_VERSION;
}
