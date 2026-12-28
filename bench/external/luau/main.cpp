// Runs a script in Luau's interpreter: optimization level 2, the debug level
// of a release, the libraries sandboxed as a host would, no native code.
// `references.sh` builds it.
//
// Usage: luau FILE
#include <Luau/Compiler.h>
#include <lua.h>
#include <lualib.h>

#include <fstream>
#include <iostream>
#include <iterator>
#include <string>

int main(int argc, char** argv) {
  if (argc != 2) {
    std::cerr << "usage: luau FILE\n";
    return 2;
  }
  std::ifstream file(argv[1]);
  std::string source{std::istreambuf_iterator<char>(file), {}};
  Luau::CompileOptions options;
  options.optimizationLevel = 2;
  options.debugLevel = 1;
  std::string bytecode = Luau::compile(source, options);
  lua_State* state = luaL_newstate();
  luaL_openlibs(state);
  luaL_sandbox(state);
  luaL_sandboxthread(state);
  int failed = luau_load(state, argv[1], bytecode.data(), bytecode.size(), 0) ||
               lua_pcall(state, 0, 0, 0);
  if (failed) std::cerr << "error: " << lua_tostring(state, -1) << "\n";
  lua_close(state);
  return failed;
}
