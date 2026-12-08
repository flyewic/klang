{
  description = "Klang v2 — daemon-first Linux PipeWire audio router, virtual device manager, and real-time DSP platform";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
    }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
      ];

      forAllSystems =
        f:
        nixpkgs.lib.genAttrs supportedSystems (
          system:
          let
            pkgs = import nixpkgs {
              inherit system;
              overlays = [ (import rust-overlay) ];
            };
          in
          f { inherit pkgs system; }
        );

      mkRustToolchain =
        pkgs:
        if builtins.pathExists ./rust-toolchain.toml then
          pkgs.rust-bin.fromRustupToolchainFile ./rust-toolchain.toml
        else
          pkgs.rust-bin.stable.latest.default.override {
            extensions = [
              "rust-src"
              "rust-analyzer"
              "clippy"
              "rustfmt"
            ];
          };

      mkPackages =
        pkgs:
        let
          lib = pkgs.lib;
          rustToolchain = mkRustToolchain pkgs;
          rustPlatform = pkgs.makeRustPlatform {
            cargo = rustToolchain;
            rustc = rustToolchain;
          };

          commonNativeBuildInputs = with pkgs; [
            pkg-config
            clang
            rustPlatform.bindgenHook
          ];

          pipewireBuildInputs = with pkgs; [
            pipewire
          ];

          guiRuntimeLibs = with pkgs; [
            libxkbcommon
            wayland
            xorg.libX11
            xorg.libXcursor
            xorg.libXi
            xorg.libXrandr
          ];

          baseMeta = {
            homepage = "https://github.com/flyewic/klang";
            license = lib.licenses.asl20;
            platforms = lib.platforms.linux;
          };

          src = lib.cleanSourceWith {
            src = ./.;
            filter =
              path: type:
              let
                baseName = baseNameOf path;
              in
              !(lib.elem baseName [
                "target"
                ".git"
                "result"
              ])
              && (lib.cleanSourceFilter path type);
          };

          mkKlangBin =
            {
              pname,
              cargoPackage,
              binName ? cargoPackage,
              extraBuildInputs ? [ ],
              extraNativeBuildInputs ? [ ],
              postFixup ? "",
              description,
            }:
            rustPlatform.buildRustPackage {
              inherit pname src;
              version = "2.0.0-dev";

              cargoLock = {
                lockFile = ./Cargo.lock;
              };

              cargoBuildFlags = [
                "--package"
                cargoPackage
                "--bin"
                binName
              ];

              # Run headless unit tests (MockPipeWire) during package build.
              cargoTestFlags = [
                "--package"
                cargoPackage
              ];

              nativeBuildInputs = commonNativeBuildInputs ++ extraNativeBuildInputs;
              buildInputs = pipewireBuildInputs ++ extraBuildInputs;

              LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";

              inherit postFixup;

              meta = baseMeta // {
                inherit description;
                mainProgram = binName;
              };
            };

          klangd = mkKlangBin {
            pname = "klangd";
            cargoPackage = "klangd";
            description = "Klang PipeWire audio routing & real-time DSP daemon";
          };

          klang = mkKlangBin {
            pname = "klang";
            cargoPackage = "klang";
            description = "Klang CLI and MCP server client for klangd";
          };

          klang-gui = mkKlangBin {
            pname = "klang-gui";
            cargoPackage = "klang-gui";
            extraNativeBuildInputs = [ pkgs.makeWrapper ];
            extraBuildInputs = guiRuntimeLibs;
            postFixup = ''
              wrapProgram $out/bin/klang-gui \
                --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath guiRuntimeLibs}"
            '';
            description = "Klang native CPUI desktop frontend";
          };

          default = pkgs.symlinkJoin {
            name = "klang-2.0.0-dev";
            paths = [
              klangd
              klang
            ];
            meta = baseMeta // {
              description = "Klang audio daemon (klangd) and CLI/MCP client (klang)";
              mainProgram = "klang";
            };
          };
        in
        {
          inherit
            klangd
            klang
            klang-gui
            default
            ;
        };

      # Shared systemd --user unit configuration for NixOS and Home Manager.
      mkSystemdService =
        {
          lib,
          cfg,
        }:
        {
          Unit = {
            Description = "Klang PipeWire audio routing and real-time DSP daemon";
            Documentation = "https://github.com/flyewic/klang";
            After = [
              "pipewire.service"
              "wireplumber.service"
            ];
            Wants = [ "pipewire.service" ];
            PartOf = [ "graphical-session.target" ];
          };
          Service = {
            Type = "simple";
            ExecStart = lib.concatStringsSep " " (
              [ "${lib.getExe cfg.package}" ] ++ map lib.escapeShellArg cfg.extraArgs
            );
            Restart = "on-failure";
            RestartSec = 2;
            Environment = lib.mapAttrsToList (k: v: "${k}=${toString v}") cfg.environment;
          };
          Install = {
            WantedBy = [ "default.target" ];
          };
        };
    in
    {
      overlays.default = final: _prev: mkPackages final;

      packages = forAllSystems ({ pkgs, ... }: mkPackages pkgs);

      devShells = forAllSystems (
        { pkgs, ... }:
        let
          rustToolchain = mkRustToolchain pkgs;
          runtimeLibs = with pkgs; [
            pipewire
            alsa-lib
            libxkbcommon
            wayland
            xorg.libX11
            xorg.libXcursor
            xorg.libXi
            xorg.libXrandr
          ];
        in
        {
          default = pkgs.mkShell {
            name = "klang-dev";

            nativeBuildInputs = with pkgs; [
              rustToolchain
              pkg-config
              clang
              llvmPackages.libclang
              just
              cargo-nextest
              cargo-deny
              cargo-shear
              socat
              jq
            ];

            buildInputs = runtimeLibs;

            LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
            LD_LIBRARY_PATH = pkgs.lib.makeLibraryPath runtimeLibs;
            RUST_BACKTRACE = "1";

            shellHook = ''
              echo "klang-dev shell ready (rustc $(rustc --version | cut -d' ' -f2))"
              echo "Socket tools available: socat, jq | Build tools: just, cargo-nextest, cargo-deny, cargo-shear"
            '';
          };
        }
      );

      checks = forAllSystems (
        { pkgs, ... }:
        let
          packages = mkPackages pkgs;
        in
        {
          inherit (packages) klangd klang;
        }
      );

      nixosModules = rec {
        klangd =
          {
            config,
            lib,
            pkgs,
            ...
          }:
          let
            cfg = config.services.klangd;
            defaultPkgs = self.packages.${pkgs.stdenv.hostPlatform.system};
          in
          {
            options.services.klangd = {
              enable = lib.mkEnableOption "Klang PipeWire audio daemon (klangd)";

              package = lib.mkOption {
                type = lib.types.package;
                default = defaultPkgs.klangd;
                description = "The klangd daemon package to run.";
              };

              cliPackage = lib.mkOption {
                type = lib.types.nullOr lib.types.package;
                default = defaultPkgs.klang;
                description = "Optional klang CLI / MCP client package to install system-wide.";
              };

              extraArgs = lib.mkOption {
                type = lib.types.listOf lib.types.str;
                default = [ ];
                description = "Extra command-line arguments passed to klangd.";
              };

              environment = lib.mkOption {
                type = lib.types.attrsOf lib.types.str;
                default = {
                  RUST_LOG = "info";
                };
                description = "Environment variables passed to the klangd user service.";
              };
            };

            config = lib.mkIf cfg.enable {
              environment.systemPackages = [
                cfg.package
              ]
              ++ lib.optional (cfg.cliPackage != null) cfg.cliPackage;

              systemd.user.services.klangd = {
                description = "Klang PipeWire audio routing and real-time DSP daemon";
                after = [
                  "pipewire.service"
                  "wireplumber.service"
                ];
                wants = [ "pipewire.service" ];
                wantedBy = [ "default.target" ];
                serviceConfig = {
                  Type = "simple";
                  ExecStart = lib.concatStringsSep " " (
                    [ "${lib.getExe cfg.package}" ] ++ map lib.escapeShellArg cfg.extraArgs
                  );
                  Restart = "on-failure";
                  RestartSec = 2;
                };
                inherit (cfg) environment;
              };
            };
          };

        default = klangd;
      };

      homeManagerModules = rec {
        klangd =
          {
            config,
            lib,
            pkgs,
            ...
          }:
          let
            cfg = config.services.klangd;
            defaultPkgs = self.packages.${pkgs.stdenv.hostPlatform.system};
            tomlFormat = pkgs.formats.toml { };
          in
          {
            options.services.klangd = {
              enable = lib.mkEnableOption "Klang PipeWire audio daemon (klangd)";

              package = lib.mkOption {
                type = lib.types.package;
                default = defaultPkgs.klangd;
                description = "The klangd daemon package to run.";
              };

              cliPackage = lib.mkOption {
                type = lib.types.nullOr lib.types.package;
                default = defaultPkgs.klang;
                description = "Optional klang CLI / MCP client package to install in home.packages.";
              };

              extraArgs = lib.mkOption {
                type = lib.types.listOf lib.types.str;
                default = [ ];
                description = "Extra command-line arguments passed to klangd.";
              };

              environment = lib.mkOption {
                type = lib.types.attrsOf lib.types.str;
                default = {
                  RUST_LOG = "info";
                };
                description = "Environment variables passed to the klangd user service.";
              };

              settings = lib.mkOption {
                type = tomlFormat.type;
                default = { };
                description = "Configuration written to $XDG_CONFIG_HOME/klang/config.toml.";
              };
            };

            config = lib.mkIf cfg.enable {
              home.packages = [
                cfg.package
              ]
              ++ lib.optional (cfg.cliPackage != null) cfg.cliPackage;

              xdg.configFile."klang/config.toml" = lib.mkIf (cfg.settings != { }) {
                source = tomlFormat.generate "klang-config.toml" cfg.settings;
              };

              systemd.user.services.klangd = mkSystemdService {
                inherit lib cfg;
              };
            };
          };

        default = klangd;
      };
    };
}
