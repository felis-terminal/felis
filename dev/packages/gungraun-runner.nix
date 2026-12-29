# The bench binary hands its run to this runner and aborts unless the two
# versions match exactly, and nixpkgs does not package it. `version` must
# equal the `gungraun` entry in ../../Cargo.lock; flake-module.nix asserts it.
{
  lib,
  rustPlatform,
  fetchCrate,
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "gungraun-runner";
  version = "0.20.2";

  src = fetchCrate {
    inherit (finalAttrs) pname version;
    hash = "sha256-NJD0Ip2p/LK8IRelE/4/MM3fQWaRPi5rSpy8qC6cUo8=";
  };

  cargoHash = "sha256-4Rk+fGC751WHAwDeTl7rp7cnHOhjX7o5Q+G3C0JqAXo=";

  # Its tests drive valgrind and fixture benchmarks the sandbox cannot run.
  doCheck = false;

  meta = {
    description = "Runner binary for gungraun (Valgrind-based benchmarks)";
    homepage = "https://github.com/gungraun/gungraun";
    license = with lib.licenses; [
      asl20
      mit
    ];
    mainProgram = "gungraun-runner";
    platforms = lib.platforms.linux;
  };
})
