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
      # The C compiler for wasm32: syntax highlighting's tree-sitter grammars are C (plan 15).
      # Unwrapped, since the cc-wrapper adds hardening flags clang rejects for wasm32.
      wasmCc = {
        CC_wasm32_unknown_unknown = "${pkgs.llvmPackages.clang-unwrapped}/bin/clang";
        AR_wasm32_unknown_unknown = "${pkgs.llvmPackages.bintools-unwrapped}/bin/llvm-ar";
      };
      commonArgs =
        wasmCc
        // {
          inherit src;
          strictDeps = true;
          # reqwest loads the platform's CA roots, and the build sandbox has none.
          SSL_CERT_FILE = "${pkgs.cacert}/etc/ssl/certs/ca-bundle.crt";
        };
      cargoArtifacts = craneLib.buildDepsOnly commonArgs;
      # pgvector ships with the dev Postgres so search (plan 06) needs no tooling change.
      postgres = pkgs.postgresql_17.withPackages (p: [p.pgvector]);
      # bge-small-en-v1.5 (D34, D93), pinned to a Hugging Face revision. A file beside the binary,
      # never inside it: the dev shell points CIRCULAR_MODEL_DIR at it and the image carries it.
      modelRev = "5c38ec7c405ec4b44b94cc5a9bb96e735b38267a";
      modelFile = name: hash:
        pkgs.fetchurl {
          url = "https://huggingface.co/BAAI/bge-small-en-v1.5/resolve/${modelRev}/${name}";
          inherit hash;
        };
      bgeSmall = pkgs.runCommand "bge-small-en-v1.5" {} ''
        dir=$out/share/circular/bge-small-en-v1.5
        mkdir -p $dir
        ln -s ${modelFile "config.json" "sha256-CU+OiRuTLyAAySz8ZjusTGIGn12K9bUnjEMGrvMIR1A="} $dir/config.json
        ln -s ${modelFile "tokenizer.json" "sha256-0kGmDV6PBMwbKz6e96SSGye/Um2fYFCrkPkmeh+eXGY="} $dir/tokenizer.json
        ln -s ${modelFile "model.safetensors" "sha256-PJ8xZlRHyJEVF2IHYiANIkWiUY1ucgisx4zZ2zF+Ia0="} $dir/model.safetensors
      '';
      modelDir = "${bgeSmall}/share/circular/bge-small-en-v1.5";
      # Must match the `wasm-bindgen` crate in Cargo.lock exactly, or `just web` fails.
      wasm-bindgen-cli = pkgs.buildWasmBindgenCli rec {
        src = pkgs.fetchCrate {
          pname = "wasm-bindgen-cli";
          version = "0.2.130";
          hash = "sha256-9Og1O/6/VC3sc5hBjoIWBErmLW2UHGMsTQO+6+m/dng=";
        };
        cargoDeps = pkgs.rustPlatform.fetchCargoVendor {
          inherit src;
          inherit (src) pname version;
          hash = "sha256-j81sUf1m5yXU4FJfGj7GV+hdqVCV8mRmNb0QIsMCjqw=";
        };
      };
      # The web GUI bundle (`just web`, plan 07 §10), with the wasm build cached by crane.
      webArgs =
        commonArgs
        // {
          pname = "circular-web";
          cargoExtraArgs = "-p circular-web";
          CARGO_BUILD_TARGET = "wasm32-unknown-unknown";
          CARGO_PROFILE = "wasm-release";
          doCheck = false;
        };
      circular-web = craneLib.buildPackage (webArgs
        // {
          cargoArtifacts = craneLib.buildDepsOnly webArgs;
          nativeBuildInputs = with pkgs; [just wasm-bindgen-cli binaryen brotli];
          # The sandbox has no /usr/bin/env for the recipe's shebang.
          buildPhaseCargoCommand = ''
            substituteInPlace justfile --replace-fail '#!/usr/bin/env bash' '#!${pkgs.bash}/bin/bash'
            just web
          '';
          installPhaseCommand = "cp -r dist $out";
          doNotPostBuildInstallCargoBinaries = true;
        });
      # The single binary, with the GUI embedded.
      binArgs =
        commonArgs
        // {
          pname = "circular";
          cargoExtraArgs = "-p circular --features web";
          doCheck = false;
        };
      circular = craneLib.buildPackage (binArgs
        // {
          cargoArtifacts = craneLib.buildDepsOnly binArgs;
          CIRCULAR_WEB_DIST = circular-web;
        });
    in {
      packages =
        {
          default = circular;
          inherit circular circular-web;
          bge-small = bgeSmall;
        }
        // lib.optionalAttrs pkgs.stdenv.isLinux {
          # The server image. Set `[server.search] model_dir = "/share/circular/bge-small-en-v1.5"`.
          container = pkgs.dockerTools.buildLayeredImage {
            name = "circular";
            tag = "latest";
            contents = [circular bgeSmall pkgs.cacert];
            config = {
              Entrypoint = ["/bin/circular"];
              Cmd = ["serve"];
              Env = ["SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"];
            };
          };
        };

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

      devShells.default = pkgs.mkShell (wasmCc // {
        name = "circular";
        packages = [
          rustToolchain
          postgres
          pkgs.just
          pkgs.cargo-nextest
          # `just web`: the GUI bundle (plan 07 §10).
          wasm-bindgen-cli
          pkgs.binaryen
          pkgs.brotli
        ];
        # Port 54339, so Circular's dev database runs next to metor-ci's on 54329.
        DATABASE_URL = "postgres://circular@127.0.0.1:54339/circular";
        # The real embedding model, for `db_api_search_bge` and local servers.
        CIRCULAR_MODEL_DIR = modelDir;
      });
    });
}
