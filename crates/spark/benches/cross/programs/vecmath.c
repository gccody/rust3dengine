#include <math.h>
#include <stdio.h>
/* vec3 components are 32-bit floats in Spark; scalars are doubles. */
typedef struct { float x, y, z; } v3;
static v3 sub(v3 a, v3 b) { return (v3){a.x - b.x, a.y - b.y, a.z - b.z}; }
static v3 add(v3 a, v3 b) { return (v3){a.x + b.x, a.y + b.y, a.z + b.z}; }
static v3 scale(v3 a, double s) { float f = (float)s; return (v3){a.x * f, a.y * f, a.z * f}; }
static float dot(v3 a, v3 b) { return a.x * b.x + a.y * b.y + a.z * b.z; }
static v3 norm(v3 a) {
  float r = 1.0f / sqrtf(dot(a, a));
  if (isfinite(r) && r > 0.0f) return (v3){a.x * r, a.y * r, a.z * r};
  return (v3){0, 0, 0};
}
static double hit_sphere(v3 o, v3 d, v3 c, double r) {
  v3 oc = sub(o, c);
  double b = dot(oc, d), cc = (double)dot(oc, oc) - r * r, disc = b * b - cc;
  if (disc < 0.0) return -1.0;
  return -b - sqrt(disc);
}
int main(void) {
  volatile int frames = 10;
  v3 o = {0, 0, 0}, light = {0.577f, 0.577f, 0.577f};
  v3 sp[4] = {{0, 0, -5}, {1.5f, 0.5f, -6}, {-1.5f, -0.5f, -4}, {0, -101, -5}};
  double radii[4] = {1.0, 1.0, 0.7, 100.0};
  long hits = 0; double shade = 0.0;
  for (int f = 0; f < frames; f++)
    for (int y = 0; y < 300; y++)
      for (int x = 0; x < 400; x++) {
        v3 d = norm((v3){(float)(((double)x - 200.0) / 300.0), (float)((150.0 - (double)y) / 300.0), -1.0f});
        double best = 1000000.0; int bi = -1;
        for (int s = 0; s < 4; s++) {
          double t = hit_sphere(o, d, sp[s], radii[s]);
          if (t > 0.0 && t < best) { best = t; bi = s; }
        }
        if (bi >= 0) {
          hits++;
          v3 p = add(o, scale(d, best));
          double l = dot(norm(sub(p, sp[bi])), light);
          if (l > 0.0) shade += l;
        }
      }
  printf("%ld\n", hits + (long)shade); return 0;
}
