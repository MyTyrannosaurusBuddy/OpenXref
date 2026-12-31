#include "math_ops.hpp"

int main() {
  int x = demo::add(1, 2);
  int y = demo::add(1, 2, 3);
  demo::Calculator calculator;
  return calculator.add(x, y) + DEMO_SCALE(1);
}
