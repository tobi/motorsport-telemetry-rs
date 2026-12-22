# The whole repository minus local build and tool state, for checks that need
# files outside the crate directories.
{ lib }:
lib.cleanSourceWith {
  src = ../.;
  filter =
    path: _type:
    !(builtins.elem (baseNameOf (toString path)) [
      ".cache"
      ".direnv"
      ".git"
      ".pi"
      "result"
      "target"
    ]);
}
