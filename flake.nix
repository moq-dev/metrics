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
      url = "github:kixel-ai/rattle2";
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
          # Remove this override when flake.lock pins rattle2 with kixel-ai/snek#568.
          # Until then, build the wasm32 sibling of snek js from the same pin.
          snek = rattle2.packages.${system}.snek.overrideAttrs (old: {
            cargoBuildFlags = old.cargoBuildFlags ++ [
              "--bin"
              "snek"
              "-p"
              "mir2llvm"
              "--example"
              "web"
            ];
            postInstall = old.postInstall + ''
              install -m755 target/*/release/examples/web "$out/bin/mir2llvm-web"
            '';
          });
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
            ];
          };

          shell = {
            inputsFrom = [ llvm ];
            inherit (llvm) MIR2LLVM_CLANG;
            RATTLE2 = rattle2.outPath;
            packages = [
              snek
              pkgs.binaryen
              pkgs.nodejs_24
            ];
          };
        };
    };
}
