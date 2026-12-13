{
  description = "Conjure, the modern build-tool for C and C++.";

  inputs = {
    nixpkgs.url = "github:nixos/nixpkgs?ref=nixos-unstable";
  };

  outputs = {
    self,
    nixpkgs,
    ...
  }: let
    systems = [
      "x86_64-linux"
      "aarch64-linux"
      "x86_64-darwin"
      "aarch64-darwin"
    ];

    eachSystem = nixpkgs.lib.genAttrs systems;

    cargo = fromTOML (builtins.readFile ./Cargo.toml);
    version = cargo.package.version;

    mkConjure = pkgs: buildType:
      pkgs.rustPlatform.buildRustPackage {
        pname = "conjure-${buildType}";
        inherit version;

        src = ./.;
        cargoLock.lockFile = ./Cargo.lock;
        inherit buildType;

        nativeBuildInputs = [pkgs.pkg-config pkgs.clang pkgs.git];
        buildInputs = [pkgs.openssl pkgs.libgit2 pkgs.zlib];

        doCheck = true;
        # The git-dependency tests make real commits; the sandbox has no
        # global git identity.
        preCheck = ''
          export GIT_AUTHOR_NAME=conjure
          export GIT_AUTHOR_EMAIL=conjure@localhost
          export GIT_COMMITTER_NAME=conjure
          export GIT_COMMITTER_EMAIL=conjure@localhost
        '';

        meta = {
          mainProgram = "conjure";
        };
      };
  in {
    packages = eachSystem (system: let
      pkgs = import nixpkgs {inherit system;};
    in {
      conjure-debug = mkConjure pkgs "debug";
      conjure-release = mkConjure pkgs "release";
      default = mkConjure pkgs "release";
    });

    devShells = eachSystem (system: let
      pkgs = import nixpkgs {inherit system;};
    in {
      default = pkgs.mkShell {
        name = "conjure";

        buildInputs = with pkgs; [
          pkg-config
          openssl
          cmake
          clang

          # cargo-llvm-cov

          ### For the test project.
          mold
          libuv
          openssl.dev
          zlib
        ];
      };
    });
  };
}
