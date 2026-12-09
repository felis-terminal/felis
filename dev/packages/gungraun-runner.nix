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
  version = "0.20.1";

  src = fetchCrate {
    inherit (finalAttrs) pname version;
    hash = "sha256-TIvwWtNDwSwbYeAl+1ODaX19WhLSlxNGny0eODFHMJ0=";
  };

  cargoHash = "sha256-mIQjRNBRddKMwPMpFZyIWX+wYDWxQK0eHnXoFaHG/H0=";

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
