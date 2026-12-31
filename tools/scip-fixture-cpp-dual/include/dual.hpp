#pragma once

#if defined(USE_ALPHA)
int choose(int value);
#elif defined(USE_BETA)
int choose(long value);
#else
#error "define USE_ALPHA or USE_BETA"
#endif

int entry();
