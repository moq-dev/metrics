{
  description = "MoQ metrics development and proof tools";

  nixConfig = {
    extra-substituters = [ "https://nix.kixel.quest" ];
    extra-trusted-public-keys = [ "nix.kixel.quest-2:VxG5pPqlpBKsAoH+pudaBvTehL5DRBbkMtblKZnK8qY=" ];
  };

  inputs = {
    nixpkgs.follows = "quest/nixpkgs";
    quest.url = "github:kixel-ai/quest";
    rattle2 = {
      url = "github:kixel-ai/snek";
      inputs.quest.follows = "quest";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      quest,
      rattle2,
    }:
    quest.lib.mkFlake {
      inherit self nixpkgs;
      rust = {
        extensions = [ "rustfmt" ];
        tools = false;
      };
      fmt.programs.taplo.enable = true;
      perSystem =
        { pkgs, system, ... }:
        let
          snek = rattle2.packages.${system}.snek;
          llvm = rattle2.devShells.${system}.llvm;
          # Keep npm's lockfile validation, but don't re-key every gate task when a package script changes.
          sdkManifest = removeAttrs (pkgs.lib.importJSON ./js/metrics/package.json) [ "scripts" ];
          sdkDeps = pkgs.buildNpmPackage {
            name = "metrics-sdk-deps";
            nodejs = pkgs.nodejs_24;
            src = pkgs.lib.fileset.toSource {
              root = ./js/metrics;
              fileset = ./js/metrics/package-lock.json;
            };
            postPatch = ''
              cp ${pkgs.writeText "package.json" (builtins.toJSON sdkManifest)} package.json
            '';
            npmDepsHash = "sha256-WkZwO2Vrz7NGcAqdyhO91R6/1aK306OlFJ2q7216OvM=";
            npmRebuildFlags = [ "--ignore-scripts" ];
            dontNpmBuild = true;
            installPhase = ''
              mkdir -p "$out"
              mv node_modules "$out/"
            '';
          };
          static = pkgs.pkgsStatic;
          # Links the foreign half of moq-metrics. snek runs rattle/metrics_server/native_ffi/image.sh without the variables
          # of this shell, so the flags are in here.
          imageCc = pkgs.writeShellScriptBin "metrics-image-cc" ''
            exec ${static.stdenv.cc}/bin/${static.stdenv.cc.targetPrefix}cc -static \
              -I${static.openssl.dev}/include -I${static.zstd.dev}/include "$@" \
              -L${static.openssl.out}/lib -L${static.zstd.out}/lib -lssl -lcrypto -lzstd
          '';
        in
        {
          # Run local checks with `nix develop .#check --command just check`.
          devShells.check = pkgs.mkShell {
            inputsFrom = [ self.devShells.${system}.lint ];
            packages = [
              pkgs.rust-bin.stable.latest.rustfmt
              pkgs.just
              pkgs.nodejs_24
              pkgs.prefetch-npm-deps
            ];
          };

          shell = {
            inputsFrom = [ llvm ];
            inherit (llvm) MIR2LLVM_CLANG;
            METRICS_SDK_NODE_MODULES = "${sdkDeps}/node_modules";
            packages = [
              snek
              pkgs.binaryen
              pkgs.nodejs_24
              pkgs.webpack-cli
              # rattle/metrics_block/ffi/zstd.rs links it.
              pkgs.zstd
              # tests/metrics_promql.mjs compares PromQL answers with Prometheus through promtool.
              pkgs.prometheus.cli
              # tests/metrics_server.rs makes certificates with it.
              pkgs.openssl
            ]
            # The server is an x86-64 program. Other hosts check its proofs without its foreign half.
            ++ pkgs.lib.optionals (system == "x86_64-linux") [
              pkgs.prometheus
              imageCc
              pkgs.strace
            ];
          };
        };
    };
}
