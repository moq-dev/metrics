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
              pkgs.bun
              pkgs.chromium
              pkgs.typescript
            ];
          };

          shell = {
            inputsFrom = [ llvm ];
            inherit (llvm) MIR2LLVM_CLANG;
            packages = [
              snek
              pkgs.binaryen
              pkgs.nodejs_24
              pkgs.bun
              pkgs.chromium
              pkgs.typescript
              # rattle/metrics_block/ffi/zstd.rs links it.
              pkgs.zstd
              # tests/metrics_promql.mjs compares PromQL answers with Prometheus through promtool.
              pkgs.prometheus.cli
              # tests/metrics_server.rs makes certificates with it.
              pkgs.openssl
            ]
            # The server is an x86-64 program. Other hosts check its proofs without its foreign half.
            ++ pkgs.lib.optional (system == "x86_64-linux") imageCc;
          };
        };
    };
}
