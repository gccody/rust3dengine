#include <stdio.h>
static double clampf(double x, double lo, double hi) { if (x < lo) return lo; if (x > hi) return hi; return x; }
static double lerp(double a, double b, double t) { return a + (b - a) * t; }
static double dist2(double ax, double ay, double bx, double by) { double dx = ax - bx, dy = ay - by; return dx * dx + dy * dy; }
static double seek(double x, double tx, double speed) { return clampf(lerp(x, tx, 0.1), x - speed, x + speed); }
int main(void) {
  volatile long n = 5000000; double x = 0, y = 0; long hits = 0;
  for (long i = 0; i < n; i++) {
    double tx = (double)(i % 1000), ty = (double)((i * 7) % 1000);
    x = seek(x, tx, 3.0); y = seek(y, ty, 3.0);
    if (dist2(x, y, tx, ty) < 100.0) hits++;
  }
  printf("%ld\n", hits + (long)x + (long)y); return 0;
}
