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
            ];
          };
        };
    };
}
