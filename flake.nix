{
  description = "Circular: a Linear-style front end for GitHub issues";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-25.11";
    crane.url = "github:ipetkov/crane";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    flake-utils.url = "github:numtide/flake-utils";
  };

  outputs = {
    nixpkgs,
    crane,
    rust-overlay,
    flake-utils,
    ...
  }:
    flake-utils.lib.eachDefaultSystem (system: let
      pkgs = import nixpkgs {
        inherit system;
        overlays = [rust-overlay.overlays.default];
      };
      inherit (pkgs) lib;
      rustToolchain = pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml;
      craneLib = (crane.mkLib pkgs).overrideToolchain rustToolchain;
      # Everything cargo reads: sources plus include_str! files, fixtures and codes.lock. Other docs
      # and plans stay out so editing them doesn't rebuild anything.
      src = lib.fileset.toSource {
        root = ./.;
        fileset = lib.fileset.unions [
          ./Cargo.toml
          ./Cargo.lock
          ./rust-toolchain.toml
          ./.config
          ./justfile
          ./crates
          # codes::tests::docs_up_to_date compares it with the registry.
          ./docs/errors.md
        ];
      };
      commonArgs = {
        inherit src;
        strictDeps = true;
        # reqwest loads the platform's CA roots, and the build sandbox has none.
        SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
      };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      # pgvector ships with the dev Postgres so search (plan 06) needs no tooling change.
      postgres = pkgs.postgresql_17.withPackages (p: [p.pgvector]);
    in {
      checks = {
        clippy = craneLib.cargoClippy (commonArgs
          // {
            inherit cargoArtifacts;
            cargoClippyExtraArgs = "--workspace --all-targets -- -D warnings";
          });
        # DB-backed tests (prefixed db_) need Postgres and run via `just test` in the devshell.
        test = craneLib.cargoNextest (commonArgs
          // {
            inherit cargoArtifacts;
            cargoNextestExtraArgs = "--workspace -E 'not test(/^db_/)'";
          });
      };

      devShells.default = pkgs.mkShell {
        name = "circular";
        packages = [
          rustToolchain
          postgres
          pkgs.just
          pkgs.cargo-nextest
        ];
        # Port 54339, so Circular's dev database runs next to metor-ci's on 54329.
        DATABASE_URL = "postgres://circular@127.0.0.1:54339/circular";
      };
    });
}
