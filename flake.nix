{
  description = "Aerogramme";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/master";
    flake-utils.url = "github:numtide/flake-utils";

    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs = {
        nixpkgs.follows = "nixpkgs";
      };
    };

    cargo2nix = {
      url = "github:superboum/cargo2nix";
      inputs = {
        nixpkgs.follows = "nixpkgs";
        flake-utils.follows = "flake-utils";
        rust-overlay.follows = "rust-overlay";
      };
    };

    albatros.url = "git+https://git.deuxfleurs.fr/Deuxfleurs/albatros.git?ref=main";
  };

  outputs = { self, albatros, nixpkgs, cargo2nix, rust-overlay, flake-utils }:
   flake-utils.lib.eachDefaultSystem(system:
      let
        ###
        #
        # --- INITIALIZATION ---
        #
        ###
        pkgs = import nixpkgs { 
          system = system;
          overlays = [
            cargo2nix.overlays.default
          ];
        };

        # @FIXME instead we should parse rust-toolchain.toml and extract version from toolchain.channel
        # we should parse it and fail if channels is not major.minor.patch.
        rust_version = "1.97.1";

        crossTargets = [
          rec { llvm = "x86_64-unknown-linux-musl"; rust = llvm; go = "amd64"; }
          rec { llvm = "aarch64-unknown-linux-musl"; rust = llvm; go = "arm64"; }
          { llvm = "armv6l-unknown-linux-musleabihf"; rust = "arm-unknown-linux-musleabihf"; go = "arm"; }
        ];

        ###
        #
        # ---- CROSS COMPILATION ---
        #
        ###
        cross = builtins.listToAttrs (map (triple: let
          # [i] isStatic is mandatory in our knowledge to get final rust binaries that do not depend on a linker
          # They also have a drawback we are aware of: it requires to recompile a C/C++ toolchain from scratch
          pkgsCross = import nixpkgs {
            system = system;
            overlays = [
              cargo2nix.overlays.default 
            ];
            crossSystem = {
              config = triple.llvm; # here we cross compile
              isStatic = true; # make sure resulting binary do not reference any linker
            };
          };

          # [i] All the patches to disable LTO that fails compilation
          k2vManifest = drv: drv.overrideCargoManifest + ''
# Rewrite Cargo.toml to disable LTO in release mode
# LTO breaks our build system with errors like "undefined reference to alloc::sync::Arc::<_>::drop_slow"
cat > Cargo.toml <<EOF
[workspace]
resolver = "2"
members = ["src/k2v-client/"]


[workspace.lints.clippy]
# pedantic lints configuration
doc_markdown = "warn"
format_collect = "warn"
manual_midpoint = "warn"
semicolon_if_nothing_returned = "warn"
unnecessary_semicolon = "warn"
unnecessary_wraps = "warn"
EOF
'';

          # [i] Select the feature set. Some features are not compatible with some architectures.
          rootFeatures = [ 
              # -- global features --
              # "aerogramme/condstore"  # @FIXME: disabled as we want to improve the design before.
            ] ++ pkgs.lib.optionals (triple.go != "arm") [
              # -- features for amd64 and arm64 only --
              "aerogramme/backtrace"
            ];

          # [i] cargo2nix misses a feature to dynamically switch a dependency.
          # Here we introduce a hotfix for the backtrace crate.
          # @FIXME: it's a hack and a fix should be upstreamed in cargo2nix instead
          # @FIXME: the simpler/proper approach would be to extend cargo2nix so it supports features
          # and generate a per-feature Cargo.nix file.
          # @FIXME: another option would be to accept the per-crate compilation approach failed
          # and switch to naersk/crate2nix/crane/etc.; accept that cargo is a black box; and pile build systems upon each other.
          # @REF: https://github.com/cargo2nix/cargo2nix/issues/248
          cargoNix =
            let
              oldStr = "\${ if false then \"backtrace\" else null }";
              newStr = "\${ if builtins.elem \"taskdump\" features then \"backtrace\" else null }";
              content = builtins.readFile ./Cargo.nix;
            in
            import (pkgsCross.writeText "Cargo.nix" (builtins.replaceStrings [ oldStr ] [ newStr ] content));

          # [i] Cargo2nix build declaration
          project = pkgsCross.rustBuilder.makePackageSet({
            inherit rootFeatures;
            packageFun = cargoNix;
            target = triple.rust;
            release = true;
            rustChannel = rust_version;
            workspaceSrc = ./.;
            packageOverrides = pkgs: pkgs.rustBuilder.overrides.all ++ [
              # Allow tokio_unstable in all our crates
              (pkgs.rustBuilder.rustLib.makeOverride {
                overrideAttrs = drv: {
                  RUSTFLAGS = (drv.RUSTFLAGS or "") + " --cfg tokio_unstable";
                };
              })

              # Fix a k2v incompatibility due to the workspace approach in garage
              (pkgs.rustBuilder.rustLib.makeOverride {
                name = "k2v-client";
                overrideAttrs = drv: {
                    overrideCargoManifest = k2vManifest drv;
                };
              })

              # aws-lc-sys needs more packages on armv6l
              (pkgs.rustBuilder.rustLib.makeOverride {
                name = "aws-lc-sys";
                overrideAttrs = drv: {
                  nativeBuildInputs = drv.nativeBuildInputs or [] ++ (if triple.go == "arm" then [ 
                    # On armv6l, cmake and bindgen-cli are required.
                    pkgs.cmake
                    pkgs.rust-bindgen # fixup phase of pkgs.rustc on doc folder is slow (10+min) here. We might want to rewrite/skip it.
                  ] else [
                    # On aarch64 and amd64, it seems aws-lc-sys has vendored some code it needs
                    # We skip injecting these dependencies to make builds faster
                  ]);
                };
              })
            ];
          });
      
          # [i] Build final objects, all derivating from the cargo2nix decl
          crate = (project.workspace.aerogramme {});

          # [i] For static builds
          bin = pkgs.stdenv.mkDerivation {
            # volontarily break the dependency chain between crate
            # and the rest of the nix ecosystem as we know our binary
            # is statically compiled and thus the deps chain wrong.
            pname = "${crate.name}-bin";
            version = crate.version;
            nativeBuildInputs = [ pkgs.removeReferencesTo ];
            dontUnpack = true;
            dontBuild = true;
            installPhase = ''
              cp ${crate.bin}/bin/aerogramme $out
              remove-references-to -t ${project.rustToolchain} $out
            '';
          };

          # [i] For container builds.
          # We add nix PKI root for HTTPS clients
          fhs = pkgs.stdenv.mkDerivation {
            pname = "${crate.name}-fhs";
            version = crate.version;
            nativeBuildInputs = [ pkgs.removeReferencesTo ];
            dontUnpack = true;
            dontBuild = true;
            installPhase = ''
              mkdir -p $out/bin
              cp ${crate.bin}/bin/aerogramme $out/bin/
              remove-references-to -t ${project.rustToolchain} $out/bin/aerogramme
              cp -r ${pkgsCross.cacert}/etc $out/
            '';
          };

          container = pkgs.dockerTools.buildImage {
            name = "dxflrs/aerogramme";
            architecture = triple.go;
            copyToRoot = fhs;
            config = {
              Entrypoint = [ "/bin/aerogramme" ];
              Cmd = [ "--dev" "provider" "daemon" ];
            };
          };


          in
          { 
            # [i] Final "cross" object is built here:
            # only some of the created objects are exposed
            name = triple.go;
            value = rec {
              inherit crate bin container;
              default = bin;
            };
          }
        ) crossTargets);

        ###
        #
        # --- MAINTENANCE AND RELEASE TOOLING ---
        # expected to be call with nix run .#tools.build and nix run .#tools.push
        # for maintenance : `nix run .#tools.fmt` and `nix run .#tools.clippy`
        ###
        tools = rec {
          version = cross.amd64.crate.version; # bind version on amd64 crate
          alba = albatros.packages.${system}.alba;

          fmt = pkgs.writeScriptBin "aerogramme-fmt" ''
#!/usr/bin/env bash
set -euxo pipefail

cargo fmt --all --check
          '';

          lints = pkgs.writeScriptBin "aerogramme-lints" ''
#!/usr/bin/env bash
set -euxo pipefail

export RUSTFLAGS="-D warnings"
cargo clippy --workspace --locked --all-targets --profile=test --no-deps
          '';

          ci = pkgs.writeScriptBin "aerogramme-ci" ''
#!/usr/bin/env bash
set -euxo pipefail
echo "--- Starting CI checks ---"

echo "Checking format..."
nix run .#tools.fmt

echo "Checking lints..."
nix run .#tools.lints

echo "--- All CI checks passed! ---"
          '';

          build = pkgs.writeScriptBin "aerogramme-build" ''
#!/usr/bin/env bash
set -euxo pipefail

# static
nix build --print-build-logs .#cross.amd64.bin -o static/linux/amd64/aerogramme
nix build --print-build-logs .#cross.arm64.bin -o static/linux/arm64/aerogramme
nix build --print-build-logs .#cross.arm.bin   -o static/linux/arm/aerogramme

# containers
nix build --print-build-logs .#cross.amd64.container -o docker/linux.amd64.tar.gz
nix build --print-build-logs .#cross.arm64.container -o docker/linux.arm64.tar.gz
nix build --print-build-logs .#cross.arm.container   -o docker/linux.arm.tar.gz
        '';

        push = pkgs.writeScriptBin "aerogramme-publish" ''
#!/usr/bin/env bash
set -euxo pipefail

${alba} static push -t aerogramme:${version} static/ 's3://download.deuxfleurs.org?endpoint=garage.deuxfleurs.fr&s3ForcePathStyle=true&region=garage' 1>&2
${alba} container push -t aerogramme:${version} docker/ 's3://registry.deuxfleurs.org?endpoint=garage.deuxfleurs.fr&s3ForcePathStyle=true&region=garage' 1>&2
${alba} container push -t aerogramme:${version} docker/ "docker://docker.io/dxflrs/aerogramme:${version}" 1>&2
        '';


        };

        shell = pkgs.mkShell {
          buildInputs = [
            pkgs.openssl
            pkgs.pkg-config
            pkgs.rust-bin.stable.${rust_version}.default
            cargo2nix.packages.${system}.cargo2nix
          ];
        };

      in
        {
          meta = {
            version = tools.version; 
          };

          devShells.default = shell;

          packages = {
            inherit cross tools;
          };
        }
    );
}
