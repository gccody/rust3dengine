#include <stdio.h>
int main(void) {
  volatile int W = 800, H = 800; int w = W, h = H; long count = 0;
  for (int py = 0; py < h; py++) {
    double ci = 2.0 * py / h - 1.0;
    for (int px = 0; px < w; px++) {
      double cr = 2.5 * px / w - 2.0, zr = 0, zi = 0; int i = 0, inside = 1;
      while (i < 100) {
        double zr2 = zr * zr, zi2 = zi * zi;
        if (zr2 + zi2 > 4.0) { inside = 0; break; }
        zi = 2.0 * zr * zi + ci; zr = zr2 - zi2 + cr; i++;
      }
      count += inside;
    }
  }
  printf("%ld\n", count); return 0;
}
