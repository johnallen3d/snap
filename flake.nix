{
  description = "snap: System 1 Rust CLI for Cloudflare Workers AI Clef decision models";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs = {
    self,
    nixpkgs,
    ...
  }: let
    systems = ["aarch64-darwin" "aarch64-linux" "x86_64-linux"];
    forAllSystems = nixpkgs.lib.genAttrs systems;
    d = self.lastModifiedDate or "19700101000000";
    at = from: len: builtins.substring from len d;
    buildVersion = "${at 0 4}-${at 4 2}-${at 6 2} ${at 8 2}:${at 10 2} UTC (${self.shortRev or self.dirtyShortRev or "unknown"})";
  in {
    packages = forAllSystems (system: let
      snap = nixpkgs.legacyPackages.${system}.callPackage ./nix/package.nix {inherit buildVersion;};
    in {
      default = snap;
      inherit snap;
    });

    checks = forAllSystems (system: let
      pkgs = nixpkgs.legacyPackages.${system};
    in {
      inherit (self.packages.${system}) snap;
      clippy = self.packages.${system}.default.overrideAttrs (old: {
        pname = "snap-clippy";
        nativeBuildInputs = (old.nativeBuildInputs or []) ++ [pkgs.clippy];
        buildPhase = ''
          cargo clippy --all-targets --offline -- -D warnings
        '';
        doCheck = false;
        installPhase = "touch $out";
      });
      fmt = pkgs.runCommand "snap-fmt" {nativeBuildInputs = [pkgs.cargo pkgs.rustfmt];} ''
        cd ${./.}
        cargo fmt --all --check
        touch $out
      '';
    });

    devShells = forAllSystems (system: let
      pkgs = nixpkgs.legacyPackages.${system};
    in {
      default = pkgs.mkShell {
        packages = [pkgs.cargo pkgs.rustc pkgs.clippy pkgs.rustfmt];
      };
    });

    formatter = forAllSystems (system: nixpkgs.legacyPackages.${system}.alejandra);
  };
}
