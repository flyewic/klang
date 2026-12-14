{
  description = "Klang — daemon-first Linux PipeWire audio router, virtual device manager, and real-time DSP platform";

  inputs = {
    nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";
    rust-overlay = {
      url = "github:oxalica/rust-overlay";
      inputs.nixpkgs.follows = "nixpkgs";
    };
    crane.url = "github:ipetkov/crane";
  };

  outputs =
    {
      self,
      nixpkgs,
      rust-overlay,
      crane,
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

      toolchainChannel = (builtins.fromTOML (builtins.readFile ./rust-toolchain.toml)).toolchain.channel;
      workspaceVersion = (builtins.fromTOML (builtins.readFile ./Cargo.toml)).workspace.package.version;

      # Minimal toolchain (rustc + cargo + rust-std only) for package builds.
      mkBuildRustToolchain = pkgs: pkgs.rust-bin.stable.${toolchainChannel}.minimal;

      # Full toolchain (with rustfmt, clippy) for the dev shell.
      mkDevRustToolchain =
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
          craneLib = (crane.mkLib pkgs).overrideToolchain mkBuildRustToolchain;
          luauFilter = path: _type: lib.hasSuffix ".luau" path;
          iconFilter = path: _type: lib.hasInfix "/assets/icons/" path && lib.hasSuffix ".png" path;
          src = lib.cleanSourceWith {
            src = ./.;
            filter =
              path: type:
              (luauFilter path type)
              || (iconFilter path type)
              || (craneLib.filterCargoSources path type);
          };

          pipewireNativeBuildInputs = with pkgs; [
            pkg-config
            clang
            rustPlatform.bindgenHook
          ];

          pipewireBuildInputs = with pkgs; [
            pipewire
            lilv
            serd
          ];

          guiRuntimeLibs = with pkgs; [
            fontconfig
            libxkbcommon
            wayland
            libx11
            libxcursor
            libxi
            libxrandr
          ];

          baseMeta = {
            homepage = "https://github.com/flyewic/klang";
            license = lib.licenses.asl20;
            platforms = lib.platforms.linux;
          };

          commonArgs = {
            inherit src;
            version = workspaceVersion;
            strictDeps = true;
            # Workspace tests run in CI via `cargo xtask check` (nextest).
            doCheck = false;
          };

          # Build third-party workspace dependencies once and reuse across binaries.
          cargoArtifacts = craneLib.buildDepsOnly (
            commonArgs
            // {
              pname = "klang";
              cargoExtraArgs = "-p klangd -p klang";
              nativeBuildInputs = pipewireNativeBuildInputs;
              buildInputs = pipewireBuildInputs;
              LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
            }
          );

          mkKlangBin =
            {
              pname,
              cargoPackage,
              binName ? cargoPackage,
              nativeBuildInputs ? [ ],
              buildInputs ? [ ],
              extraEnv ? { },
              postFixup ? "",
              description,
            }:
            craneLib.buildPackage (
              commonArgs
              // extraEnv
              // {
                inherit
                  pname
                  cargoArtifacts
                  nativeBuildInputs
                  buildInputs
                  postFixup
                  ;

                cargoExtraArgs = "--package ${cargoPackage} --bin ${binName}";

                meta = baseMeta // {
                  inherit description;
                  mainProgram = binName;
                };
              }
            );

          klangd = mkKlangBin {
            pname = "klangd";
            cargoPackage = "klangd";
            nativeBuildInputs = pipewireNativeBuildInputs;
            buildInputs = pipewireBuildInputs;
            extraEnv = {
              LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
            };
            description = "Klang PipeWire audio routing & real-time DSP daemon";
          };

          klang = mkKlangBin {
            pname = "klang";
            cargoPackage = "klang";
            description = "Klang CLI client for klangd";
          };

          klangGuiDesktopItem = pkgs.makeDesktopItem {
            name = "dev.klang.Klang";
            desktopName = "Klang";
            genericName = "Audio Router & DSP Console";
            comment = "PipeWire audio router, virtual device manager, and real-time DSP console";
            exec = "klang-gui";
            icon = "dev.klang.Klang";
            terminal = false;
            categories = [
              "AudioVideo"
              "Audio"
              "Mixer"
            ];
            startupWMClass = "dev.klang.Klang";
          };

          klang-gui = mkKlangBin {
            pname = "klang-gui";
            cargoPackage = "klang-gui";
            nativeBuildInputs = pipewireNativeBuildInputs ++ [ pkgs.makeWrapper ];
            buildInputs = pipewireBuildInputs ++ guiRuntimeLibs;
            extraEnv = {
              LIBCLANG_PATH = "${pkgs.llvmPackages.libclang.lib}/lib";
            };
            postFixup = ''
              wrapProgram $out/bin/klang-gui \
                --prefix LD_LIBRARY_PATH : "${lib.makeLibraryPath guiRuntimeLibs}"
              mkdir -p $out/share/applications $out/share/icons/hicolor
              cp ${klangGuiDesktopItem}/share/applications/*.desktop $out/share/applications/
              cp -r ${./assets/icons/hicolor}/. $out/share/icons/hicolor/
            '';
            description = "Klang native CPUI desktop frontend";
          };

          klang-control = mkKlangBin {
            pname = "klang-control";
            cargoPackage = "klang-control";
            nativeBuildInputs = [ pkgs.pkg-config ];
            buildInputs = [ pkgs.alsa-lib ];
            description = "Klang optional MIDI, OSC, and hotkey control-surface daemon";
          };

          klang-desktop = mkKlangBin {
            pname = "klang-desktop";
            cargoPackage = "klang-desktop";
            description = "Klang optional desktop session and app-triggered profile lease daemon";
          };

          default = pkgs.symlinkJoin {
            name = "klang-${workspaceVersion}";
            paths = [
              klangd
              klang
            ];
            meta = baseMeta // {
              description = "Klang audio daemon (klangd) and CLI client (klang)";
              mainProgram = "klang";
            };
          };
        in
        {
          inherit
            klangd
            klang
            klang-gui
            klang-control
            klang-desktop
            default
            ;
        };

      # Matches klang-config's validate_slug rules so invalid profile names fail cleanly at Nix eval time.
      isValidProfileSlug =
        lib: name:
        name != ""
        && name != "."
        && name != ".."
        && !(lib.hasInfix ".." name)
        && builtins.match "[A-Za-z0-9._-]+" name != null;

      mkProfileFiles =
        {
          lib,
          tomlFormat,
          profiles,
        }:
        lib.mapAttrs' (
          name: profile:
          assert lib.assertMsg (isValidProfileSlug lib name)
            "services.klangd.profiles: invalid profile name '${name}' (allowed: [A-Za-z0-9._-]+, no '..')";
          lib.nameValuePair "klang/profiles/${name}.toml" {
            source = tomlFormat.generate "klang-profile-${name}.toml" profile;
          }
        ) profiles;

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
            BindsTo = [ "pipewire.service" ];
            PartOf = [ "pipewire.service" ];
          };
          Service = {
            Type = "simple";
            ExecStart = lib.concatStringsSep " " (
              [ "${lib.getExe cfg.package}" ] ++ map lib.escapeShellArg cfg.extraArgs
            );
            Restart = "on-failure";
            RestartSec = 2;
            # `system.restart` exits 75 so systemd starts the current ExecStart (new store path).
            SuccessExitStatus = 75;
            RestartForceExitStatus = 75;
            # Restart in place so units bound to klangd (klang-control) aren't stopped (systemd 254+).
            RestartMode = "direct";
            Environment = lib.mapAttrsToList (k: v: "${k}=${toString v}") cfg.environment;
          };
          Install = {
            WantedBy = [ "default.target" ];
          };
        };
    in
    {
      overlays.default =
        final: prev:
        let
          pkgsWithRust =
            if final ? rust-bin then
              final
            else
              final // { inherit ((import rust-overlay) final prev) rust-bin; };
        in
        builtins.removeAttrs (mkPackages pkgsWithRust) [ "default" ];

      packages = forAllSystems ({ pkgs, ... }: mkPackages pkgs);

      devShells = forAllSystems (
        { pkgs, ... }:
        let
          rustToolchain = mkDevRustToolchain pkgs;
          runtimeLibs = with pkgs; [
            pipewire
            lilv
            serd
            alsa-lib
            stdenv.cc.cc.lib
            fontconfig
            libxkbcommon
            wayland
            libx11
            libxcursor
            libxi
            libxrandr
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
              rustPlatform.bindgenHook
              gnumake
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
              echo "Socket tools available: socat, jq | Build tools: make, cargo-nextest, cargo-deny, cargo-shear"
            '';
          };
        }
      );

      checks = forAllSystems (
        { pkgs, system }:
        let
          packages = mkPackages pkgs;
          dummyPkg =
            name:
            (pkgs.writeShellScriptBin name "exit 0")
            // {
              meta.mainProgram = name;
            };

          mkNixosEval =
            klangdCfg:
            nixpkgs.lib.nixosSystem {
              inherit system;
              modules = [
                self.nixosModules.klangd
                (
                  { lib, ... }:
                  {
                    system.stateVersion = "24.11";
                    fileSystems."/" = {
                      device = "/dev/null";
                      fsType = "ext4";
                    };
                    boot.loader.grub.enable = false;
                    services.klangd = {
                      package = lib.mkForce (dummyPkg "klangd");
                      cliPackage = lib.mkForce (dummyPkg "klang");
                    }
                    // klangdCfg;
                  }
                )
              ];
            };

          nixosEval = mkNixosEval {
            enable = true;
            settings = {
              default_profile = "gaming";
              max_gain_db = 6.0;
            };
            profiles.gaming = {
              virtual_nodes = [
                {
                  id = "comms";
                  label = "Comms";
                  kind = "sink";
                  channels = 2;
                }
              ];
              rules = [ ];
            };
          };
          nixosDisabledEval = mkNixosEval {
            enable = false;
            settings.default_profile = "gaming";
            profiles.gaming.rules = [ ];
          };
          nixosEmptySettingsEval = mkNixosEval {
            enable = true;
          };

          mkHmEval =
            klangdCfg:
            nixpkgs.lib.evalModules {
              specialArgs = {
                inherit pkgs;
              };
              modules = [
                (
                  { lib, ... }:
                  {
                    options = {
                      home.packages = lib.mkOption {
                        type = lib.types.listOf lib.types.package;
                        default = [ ];
                      };
                      xdg.configFile = lib.mkOption {
                        type = lib.types.attrsOf (
                          lib.types.submodule {
                            options.source = lib.mkOption {
                              type = lib.types.path;
                            };
                          }
                        );
                        default = { };
                      };
                      systemd.user.services = lib.mkOption {
                        type = lib.types.attrsOf lib.types.attrs;
                        default = { };
                      };
                    };
                  }
                )
                self.homeManagerModules.klangd
                (
                  { lib, ... }:
                  {
                    services.klangd = {
                      package = lib.mkForce (dummyPkg "klangd");
                      cliPackage = lib.mkForce (dummyPkg "klang");
                    }
                    // klangdCfg;
                  }
                )
              ];
            };

          hmEval = mkHmEval {
            enable = true;
            settings = {
              default_profile = "gaming";
              max_gain_db = 6.0;
            };
            profiles.gaming = {
              virtual_nodes = [
                {
                  id = "comms";
                  label = "Comms";
                  kind = "sink";
                  channels = 2;
                }
              ];
              rules = [ ];
            };
          };
          hmDisabledEval = mkHmEval {
            enable = false;
            settings.default_profile = "gaming";
            profiles.gaming.rules = [ ];
          };
          hmEmptySettingsEval = mkHmEval {
            enable = true;
          };
        in
        {
          inherit (packages) klangd klang;

          nixos-module-eval =
            assert !(nixosDisabledEval.config.environment.etc ? "klang/config.toml");
            assert !(nixosDisabledEval.config.environment.etc ? "klang/profiles/gaming.toml");
            assert !(nixosEmptySettingsEval.config.environment.etc ? "klang/config.toml");
            pkgs.runCommand "klang-nixos-module-eval" { } ''
              grep -q 'default_profile = "gaming"' "${nixosEval.config.environment.etc."klang/config.toml".source}"
              grep -q 'id = "comms"' "${nixosEval.config.environment.etc."klang/profiles/gaming.toml".source}"
              test -n "${nixosEval.config.systemd.user.services.klangd.serviceConfig.ExecStart}"
              touch "$out"
            '';

          home-manager-module-eval =
            assert !(hmDisabledEval.config.xdg.configFile ? "klang/config.toml");
            assert !(hmDisabledEval.config.xdg.configFile ? "klang/profiles/gaming.toml");
            assert !(hmEmptySettingsEval.config.xdg.configFile ? "klang/config.toml");
            pkgs.runCommand "klang-home-manager-module-eval" { } ''
              grep -q 'default_profile = "gaming"' "${hmEval.config.xdg.configFile."klang/config.toml".source}"
              grep -q 'id = "comms"' "${hmEval.config.xdg.configFile."klang/profiles/gaming.toml".source}"
              test -n "${hmEval.config.systemd.user.services.klangd.Service.ExecStart}"
              touch "$out"
            '';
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
                description = "Optional klang CLI client package to install system-wide.";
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
                description = "System-wide configuration written to /etc/klang/config.toml.";
              };

              profiles = lib.mkOption {
                type = lib.types.attrsOf tomlFormat.type;
                default = { };
                description = "Declarative profiles written to /etc/klang/profiles/<name>.toml.";
              };
            };

            config = lib.mkIf cfg.enable {
              environment.systemPackages = [
                cfg.package
              ]
              ++ lib.optional (cfg.cliPackage != null) cfg.cliPackage;

              environment.etc = lib.mkMerge [
                (lib.mkIf (cfg.settings != { }) {
                  "klang/config.toml".source = tomlFormat.generate "klang-config.toml" cfg.settings;
                })
                (mkProfileFiles {
                  inherit lib tomlFormat;
                  inherit (cfg) profiles;
                })
              ];

              systemd.user.services.klangd = {
                description = "Klang PipeWire audio routing and real-time DSP daemon";
                after = [
                  "pipewire.service"
                  "wireplumber.service"
                ];
                wants = [ "pipewire.service" ];
                bindsTo = [ "pipewire.service" ];
                partOf = [ "pipewire.service" ];
                wantedBy = [ "default.target" ];
                serviceConfig = {
                  Type = "simple";
                  ExecStart = lib.concatStringsSep " " (
                    [ "${lib.getExe cfg.package}" ] ++ map lib.escapeShellArg cfg.extraArgs
                  );
                  Restart = "on-failure";
                  RestartSec = 2;
                  # `system.restart` exits 75 so systemd starts the current ExecStart (new store path).
                  SuccessExitStatus = 75;
                  RestartForceExitStatus = 75;
                  # Restart in place so units bound to klangd (klang-control) aren't stopped (systemd 254+).
                  RestartMode = "direct";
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
                description = "Optional klang CLI client package to install in home.packages.";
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

              profiles = lib.mkOption {
                type = lib.types.attrsOf tomlFormat.type;
                default = { };
                description = "Declarative profiles written to $XDG_CONFIG_HOME/klang/profiles/<name>.toml.";
              };
            };

            config = lib.mkIf cfg.enable {
              home.packages = [
                cfg.package
              ]
              ++ lib.optional (cfg.cliPackage != null) cfg.cliPackage;

              xdg.configFile = lib.mkMerge [
                (lib.mkIf (cfg.settings != { }) {
                  "klang/config.toml".source = tomlFormat.generate "klang-config.toml" cfg.settings;
                })
                (mkProfileFiles {
                  inherit lib tomlFormat;
                  inherit (cfg) profiles;
                })
              ];

              systemd.user.services.klangd = mkSystemdService {
                inherit lib cfg;
              };
            };
          };

        default = klangd;
      };
    };
}
