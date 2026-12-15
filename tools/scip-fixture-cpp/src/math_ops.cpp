#include "math_ops.hpp"

namespace demo {

int add(int a, int b) { return a + b; }

int add(int a, int b, int c) { return a + b + c; }

int Calculator::add(int a, int b) const { return value_ + a + b; }

#ifdef ENABLE_EXTRA
int extra_bonus(int value) { return DEMO_SCALE(value) + 1; }
#endif

}  // namespace demo
