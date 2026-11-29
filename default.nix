let
  sources = import ./npins;
  pkgs = import sources.nixpkgs { };
  lib = pkgs.lib;

  inherit ((lib.importTOML ./Cargo.toml).package) name version;
in
{
  devShell = pkgs.mkShell {
    nativeBuildInputs = with pkgs; [
      cargo
      rustc
      rust-analyzer
      rustfmt
      clippy
    ];
    RUST_SRC_PATH = "${pkgs.rust.packages.stable.rustPlatform.rustLibSrc}";
  };

  package = pkgs.rustPlatform.buildRustPackage {
    pname = name;
    inherit version;

    src = lib.fileset.toSource {
      root = ./.;
      fileset = lib.fileset.unions [
        ./Cargo.toml
        ./Cargo.lock
        ./src
      ];
    };

    cargoLock = {
      lockFile = ./Cargo.lock;
      outputHashes = {
        "geo-offset-0.4.0" = "sha256-DNSwEell3nYZcBmmbAVSFt+Vsc7zTDWJ/SME6rFK5iE=";
      };
    };
  };
}
