{
  lib,
  rustPlatform,
  buildVersion ? null,
}:
rustPlatform.buildRustPackage {
  pname = "snap";
  version = "0.1.0";

  src = lib.cleanSourceWith {
    src = ../.;
    filter = path: type:
      (lib.cleanSourceFilter path type)
      && !(builtins.elem (baseNameOf path) ["target" "nix" "flake.nix" "flake.lock" "README.md"]);
  };

  cargoLock.lockFile = ../Cargo.lock;

  env = lib.optionalAttrs (buildVersion != null) {SNAP_BUILD_VERSION = buildVersion;};

  meta = {
    description = "System 1 Rust CLI for Cloudflare Workers AI Clef decision models";
    homepage = "https://github.com/johnallen3d/snap";
    license = lib.licenses.mit;
    mainProgram = "snap";
    platforms = lib.platforms.unix;
  };
}
