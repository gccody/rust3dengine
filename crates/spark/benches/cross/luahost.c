/* Embeds Lua, registers host.noop(x) -> x, runs a file. */
#include <stdio.h>
#include "lua.h"
#include "lauxlib.h"
#include "lualib.h"
static long calls = 0;
static int noop(lua_State *L) { calls++; lua_pushnumber(L, luaL_checknumber(L, 1)); return 1; }
int main(int argc, char **argv) {
  lua_State *L = luaL_newstate();
  luaL_openlibs(L);
  lua_newtable(L);
  lua_pushcfunction(L, noop);
  lua_setfield(L, -2, "noop");
  lua_setglobal(L, "host");
  if (luaL_dofile(L, argv[1])) { fprintf(stderr, "%s\n", lua_tostring(L, -1)); return 1; }
  lua_close(L);
  return 0;
}
