#pragma once

#define DEMO_SCALE(value) ((value) * 2)

namespace demo {

int add(int a, int b);
int add(int a, int b, int c);

class Calculator {
 public:
  int add(int a, int b) const;
  int value() const { return value_; }

 private:
  int value_ = 1;
};

#ifdef ENABLE_EXTRA
int extra_bonus(int value);
#endif

}  // namespace demo
