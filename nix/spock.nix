{
  lib,
  stdenvNoCC,
  fetchurl,
}:
let
  version = "0.16.0";
  sources = {
    x86_64-linux = {
      url = "https://github.com/leostera/spock/releases/download/v${version}/spock-x86_64-unknown-linux-musl.tar.gz";
      sha256 = "42a763ad81e02e09602b8cb2dfb3a19297e69ad5bd2b0f24a077dad1ea5f0b8d";
    };
    aarch64-linux = {
      url = "https://github.com/leostera/spock/releases/download/v${version}/spock-aarch64-unknown-linux-musl.tar.gz";
      sha256 = "b561c9882210d56e11120732832b9d533ca60f95005ad021d92822e29278758f";
    };
    x86_64-darwin = {
      url = "https://github.com/leostera/spock/releases/download/v${version}/spock-x86_64-apple-darwin.tar.gz";
      sha256 = "b255c9a00ba2876e3be99c6d8651d4dc16a2d9bd7de083a0fbfb543b8fedcc92";
    };
    aarch64-darwin = {
      url = "https://github.com/leostera/spock/releases/download/v${version}/spock-aarch64-apple-darwin.tar.gz";
      sha256 = "026710743c053cb3920ae4b8332eafd1c7e1a08d5dd32957ae31d297b709d603";
    };
  };
  system = stdenvNoCC.hostPlatform.system;
  source = sources.${system} or (throw "spock: unsupported system ${system}");
in
stdenvNoCC.mkDerivation {
  pname = "spock";
  inherit version;
  src = fetchurl source;
  sourceRoot = ".";
  installPhase = ''
    install -Dm755 spock "$out/bin/spock"
  '';
  meta = {
    description = "Statically typed, natively compiled model checking and proof toolkit";
    homepage = "https://spock.leostera.dev";
    mainProgram = "spock";
    platforms = builtins.attrNames sources;
  };
}
