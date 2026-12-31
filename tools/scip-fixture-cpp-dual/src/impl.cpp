#include "dual.hpp"

#if defined(USE_ALPHA)
int choose(int value) { return value + 1; }
#elif defined(USE_BETA)
int choose(long value) { return static_cast<int>(value) + 2; }
#endif
