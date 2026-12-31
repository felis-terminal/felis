# Development partition (partitions.dev in ../flake.nix): toolchains,
# shells, checks, formatters, hooks. Evaluated only for dev outputs, so
# dev-only inputs never burden users of the root flake.
{ inputs, ... }:
{
  imports = [
    inputs.treefmt-nix.flakeModule
    inputs.git-hooks.flakeModule
    ./bench/devshell.nix
  ];

  perSystem =
    {
      config,
      pkgs,
      system,
      ...
    }:
    let
      mkNightlyToolchain =
        targets:
        pkgs.rust-bin.selectLatestNightlyWith (
          t:
          t.default.override {
            extensions = [
              "rust-src"
              "rust-analyzer"
              "llvm-tools-preview"
            ];
            inherit targets;
          }
        );
      # Includes wasm32-unknown-unknown so CI guards felis-client-core's portable core against feature-split bitrot.
      rustToolchain = mkNightlyToolchain [ "wasm32-unknown-unknown" ];

      # Kept out of default toolchain so mingw cc never shadows the native compiler (which breaks libFuzzer builds).
      windowsRustToolchain = mkNightlyToolchain [
        "x86_64-pc-windows-gnu"
        "x86_64-pc-windows-msvc"
      ];

      # rust-overlay keys stable releases by full x.y.z, while Cargo.toml's rust-version may omit the patch version.
      msrvVersion = (builtins.fromTOML (builtins.readFile ../Cargo.toml)).workspace.package.rust-version;
      msrvFull =
        if builtins.match "[0-9]+\\.[0-9]+" msrvVersion != null then "${msrvVersion}.0" else msrvVersion;
      msrvToolchain = pkgs.rust-bin.stable.${msrvFull}.default;

      runtimeLibs =
        with pkgs;
        [
          fontconfig
          freetype
        ]
        ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
          vulkan-loader
          libxkbcommon
          wayland
          libGL
          libx11
          libxcursor
          libxi
          libxrandr
          libxcb
        ];

      esctest = pkgs.callPackage ./packages/esctest.nix { };

      # The Nix profile aggregates terminfo automatically, but dev shells do not;
      # without this, programs in dev-daemon sessions abort with "unknown terminal type".
      felisTerminfo =
        pkgs.runCommand "felis-terminfo"
          {
            nativeBuildInputs = [ pkgs.ncurses ];
          }
          ''
            bash ${../nix/compile-terminfo.sh} \
              ${../crates/felis-daemon/terminfo/felis.terminfo} $out/share/terminfo
          '';

      # The version unicode-width encodes: tools/unicode/gen_tables.py derives
      # the property tables unicode-width does not expose from it, and a
      # skew between the two draws an emoji in one cell.
      ucd = pkgs.fetchzip {
        url = "https://www.unicode.org/Public/18.0.0/ucd/UCD.zip";
        stripRoot = false;
        hash = "sha256-xD3LVehqP02v8fsF01BmogKljnjQxnfdc6iqLTcu7FQ=";
      };

      # Noto Sans Mono is excluded so Family::Monospace resolves to Monaspace in shaping tests.
      # Pinned font set prevents tests from skipping silently on machines lacking ligature or emoji fonts.
      # The CJK faces are subset to 葛 because the full collection is 32 MB; the subsets keep their cmap 14 entries.
      # Only the Monaspace faces a test names are copied: every isolated fontconfig rescans this directory, and the full set cost ~1 s per test.
      # Felis Trak Probe is Monaspace Neon Var given a `trak` table, which no pinned face carries. It sits outside share/fonts so no stack discovers it; tests load it by path.
      # The color probes sit there too, for the same reason: emoji fallback in other tests must not find them. OpenMoji is the real COLRv0 face, subset to a dozen emoji; its layers are ones hinting moves.
      # Both emoji faces are upstream's prebuilt files, not the nixpkgs packages: those build from source per system, and their PNG and COLR encoders give different bytes on darwin, which breaks the goldens.
      notoColorEmoji = pkgs.fetchurl {
        url = "https://raw.githubusercontent.com/googlefonts/noto-emoji/v2.051/fonts/NotoColorEmoji.ttf";
        hash = "sha256-cqY1yz0vNSTFFiDN3kBrIXIE6KagbGoJb/jtS1/W4ns=";
      };
      openmojiColor = pkgs.fetchurl {
        url = "https://raw.githubusercontent.com/hfg-gmuend/openmoji/17.0.0/font/OpenMoji-color-colr0_svg/OpenMoji-color-colr0_svg.ttf";
        hash = "sha256-o89sNEvMh7zZHEIoUS4dQXEhI5wHF2jB5HgQM0MHBq0=";
      };
      # The COLRv1 faces sit in share/colrv1, outside share/fonts and outside the color probes the
      # face goldens walk: the variable test font has 44 axes, and the walk sweeps each. Noto's COLRv1
      # build is Fedora's only color emoji face; the subset keeps a flag, skin tones, ZWJ families, a
      # keycap, a source-in glyph and the deepest paint graph. The color-fonts pair are googlefonts'
      # paint-graph test fonts.
      notoColrV1 = pkgs.fetchurl {
        url = "https://raw.githubusercontent.com/googlefonts/noto-emoji/v2.051/fonts/Noto-COLRv1.ttf";
        hash = "sha256-CuV/5YZFY4UjujXziNk3OdKSU5qay4TfVwDIGx4aKNI=";
      };
      colrV1TestGlyphs = pkgs.fetchurl {
        url = "https://raw.githubusercontent.com/googlefonts/color-fonts/e830e042b0e93fd5b0197a7fe9f0398f6d87f467/fonts/test_glyphs-glyf_colr_1.ttf";
        hash = "sha256-iqYRscqXBErG8T3Jgv3iklZhLwpazG70fKVBp6W5myg=";
      };
      colrV1TestGlyphsVariable = pkgs.fetchurl {
        url = "https://raw.githubusercontent.com/googlefonts/color-fonts/e830e042b0e93fd5b0197a7fe9f0398f6d87f467/fonts/test_glyphs-glyf_colr_1_variable.ttf";
        hash = "sha256-rVdaCdZ0iuvLO5D/04TGTVxktf2ZJ5Z+fNfMDXDJjTQ=";
      };
      testFonts =
        pkgs.runCommand "felis-test-fonts"
          { nativeBuildInputs = [ (pkgs.python3.withPackages (ps: [ ps.fonttools ])) ]; }
          ''
            mkdir -p $out/share/fonts/opentype $out/share/fonts/truetype
            for family in Neon Argon ArgonNF Xenon; do
              for face in ${pkgs.monaspace}/share/fonts/opentype/Monaspace$family-*.otf; do
                case "$face" in
                  *Wide*) ;;
                  *) cp "$face" $out/share/fonts/opentype/ ;;
                esac
              done
            done
            cp ${pkgs.monaspace}/share/fonts/truetype/MonaspaceNeonFrozen-{Regular,Bold,Italic,BoldItalic,WideRegular}.ttf \
              "${pkgs.monaspace}/share/fonts/truetype/Monaspace Neon Var.ttf" \
              $out/share/fonts/truetype/
            cp ${pkgs.noto-fonts}/share/fonts/noto/NotoSansSymbols.ttf $out/share/fonts/
            cp ${pkgs.noto-fonts}/share/fonts/noto/NotoSansSymbols2-Regular.otf $out/share/fonts/
            cp ${notoColorEmoji} $out/share/fonts/NotoColorEmoji.ttf
            pyftsubset ${pkgs.noto-fonts-cjk-sans}/share/fonts/opentype/noto-cjk/NotoSansCJK-VF.otf.ttc \
              --font-number=0 --unicodes=U+845B,U+E0100-E0101 --output-file=$out/share/fonts/NotoSansCJKjp-Kuzu.otf
            pyftsubset ${pkgs.noto-fonts-cjk-sans}/share/fonts/opentype/noto-cjk/NotoSansCJK-VF.otf.ttc \
              --font-number=2 --unicodes=U+845B,U+E0100-E0101 --output-file=$out/share/fonts/NotoSansCJKsc-Kuzu.otf
            pyftsubset "${pkgs.monaspace}/share/fonts/truetype/Monaspace Neon Var.ttf" \
              --unicodes=U+0020-007E --layout-features='*' --name-IDs='*' --output-file=trak-probe.ttf
            mkdir -p $out/share/trak-probe
            python3 - trak-probe.ttf $out/share/trak-probe/FelisTrakProbe.ttf <<'EOF'
            import sys
            from fontTools.ttLib import TTFont, newTable
            from fontTools.ttLib.tables._t_r_a_k import TrackData, TrackTableEntry

            font = TTFont(sys.argv[1])
            for record in font["name"].names:
                text = record.toUnicode()
                for old, new in [("Monaspace Neon Var", "Felis Trak Probe"), ("MonaspaceNeonVar", "FelisTrakProbe"),
                                 ("Monaspace Neon", "Felis Trak Probe"), ("MonaspaceNeon", "FelisTrakProbe")]:
                    text = text.replace(old, new)
                record.string = text
            trak = newTable("trak")
            trak.version = 1.0
            trak.format = 0
            trak.horizData = TrackData({0.0: TrackTableEntry({12.0: 100, 24.0: -50}, nameIndex=256)})
            trak.vertData = TrackData()
            font["trak"] = trak
            assert "STAT" in font
            font.save(sys.argv[2])
            EOF
            python3 ${./color-probes.py} $out/share/color-probe
            pyftsubset ${openmojiColor} \
              --unicodes=U+1F600,U+2764,U+1F980,U+1F44D,U+1F389,U+2705,U+2B50,U+1F525,U+1F431,U+1F308,U+1F363,U+1F680 \
              --drop-tables+=SVG --output-file=$out/share/color-probe/FelisColrProbe.ttf
            mkdir -p $out/share/colrv1
            pyftsubset ${notoColrV1} \
              --unicodes=U+0023,U+0031,U+200D,U+20E3,U+FE0F,U+2764,U+2B50,U+2705,U+1F600,U+1F602,U+1F525,U+1F44D,U+1F3FB,U+1F3FD,U+1F3FE,U+1F3FF,U+1F468,U+1F469,U+1F467,U+1F9D1,U+1F384,U+1F430,U+1F1EF,U+1F1F5,U+1F1EA,U+1F1E8,U+1F1E6,U+1F308,U+1F680,U+1F431,U+1F389 \
              --output-file=$out/share/colrv1/FelisColrV1Probe.ttf
            cp ${colrV1TestGlyphs} $out/share/colrv1/test_glyphs-glyf_colr_1.ttf
            cp ${colrV1TestGlyphsVariable} $out/share/colrv1/test_glyphs-glyf_colr_1_variable.ttf
          '';

      kani = pkgs.callPackage ./packages/kani { };

      gungraunRunner =
        let
          runner = pkgs.callPackage ./packages/gungraun-runner.nix { };
          locked =
            (pkgs.lib.findFirst (p: p.name == "gungraun") (throw "gungraun is missing from Cargo.lock")
              (builtins.fromTOML (builtins.readFile ../Cargo.lock)).package
            ).version;
        in
        assert pkgs.lib.assertMsg (
          runner.version == locked
        ) "dev/packages/gungraun-runner.nix pins ${runner.version} but Cargo.lock has gungraun ${locked}";
        runner;

      toolsPython = pkgs.python3.withPackages (ps: [
        ps.pytest
        ps.pytest-xdist
      ]);

      devTools =
        with pkgs;
        [
          pkg-config
          just
          prek
          cargo-deny
          cargo-machete
          cargo-semver-checks
          release-plz
          lychee
          cargo-nextest
          cargo-insta
          cargo-fuzz
          cargo-mutants
          cargo-watch
          samply
          cargo-flamegraph
          # Tools the integration tests drive; a test missing one fails.
          esctest
          vttest
          # sshd usually lives outside the default PATH (/usr/sbin).
          openssh
          fish
          zsh
          less
          neovim
          toolsPython
          yq-go
          buf
          protoc-gen-prost
          config.treefmt.build.wrapper
        ]
        ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [
          # Fast linker for the per-mutant relinks (and dev builds generally).
          mold
          # The instruction-count bench gate (`just bench-gate-ir`).
          valgrind
          gungraunRunner
          # gungraun runs callgrind under `setarch <arch> -R`; a BusyBox setarch
          # earlier on PATH (the CI runner's) accepts only linux32/linux64.
          util-linux
        ];
    in
    {
      # Overrides the root default: dev shells and checks need the nightly
      # and stable toolchains from rust-overlay.
      _module.args.pkgs = import inputs.nixpkgs {
        inherit system;
        overlays = [ inputs.rust-overlay.overlays.default ];
      };

      checks = {
        # MSRV gate as a derivation rather than a CI cargo job: run under cargo
        # it grew a second toolchain's worth of artifacts in the Forgejo runner's
        # shared CARGO_TARGET_DIR while reusing none of the nightly build job's,
        # since a stable rustc means a different unit hash. Here it carries its
        # own store-cached dependency build and leaves that directory alone.
        msrv =
          let
            craneLibMsrv = (inputs.crane.mkLib pkgs).overrideToolchain msrvToolchain;
            # --all-features over the shipped feature set: the gate has to reach
            # every cfg-gated path, not only the ones the package turns on.
            cargoArgs = "--locked --workspace --all-targets --all-features";
            args = config.packages.felis.commonArgs // {
              pname = "felis-msrv";
              cargoExtraArgs = cargoArgs;
            };
          in
          craneLibMsrv.mkCargoDerivation (
            builtins.removeAttrs args [ "cargoExtraArgs" ]
            // {
              # check over build: the question is whether the language and std
              # surface the code uses exists in the floor release, not codegen.
              cargoArtifacts = craneLibMsrv.buildDepsOnly (
                args // { cargoBuildCommand = "cargoWithProfile check"; }
              );
              buildPhaseCargoCommand = "cargoWithProfile check ${cargoArgs}";
            }
          );

        # Evaluates module options during `nix flake check`.
        # `package` is stubbed so this check evaluates the module rather than
        # building felis (gated by packages.felis; the cargo work here is msrv's).
        # `settings`, `notifications` and the shell integrations are populated to exercise TOML generation,
        # systemd/launchd units and the generated shell startup files.
        # stylix stays out to avoid carrying a Stylix flake input for an optional target.
        home-manager-module =
          (inputs.home-manager.lib.homeManagerConfiguration {
            inherit pkgs;
            modules = [
              inputs.self.homeManagerModules.felis
              {
                # Home Manager's manual generation dominates check build time while testing nothing in felis.
                manual.manpages.enable = false;
                home = {
                  username = "felis";
                  homeDirectory = if pkgs.stdenv.hostPlatform.isDarwin then "/Users/felis" else "/home/felis";
                  stateVersion = "24.11";
                };
                programs.felis = {
                  enable = true;
                  package = pkgs.writeShellScriptBin "felis" "";
                  settings = {
                    font = {
                      family = "Monaspace Neon";
                      size = 14.0;
                    };
                    theme.background = "#0d0d12";
                  };
                  notifications.enable = true;
                  enableZshIntegration = true;
                  enableSshIntegration = true;
                };
                programs.zsh.enable = true;
                programs.bash.enable = true;
                programs.fish.enable = true;
              }
            ];
          }).activationPackage;
      }
      // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        # cairo, as kitty draws through it, is the COLR oracle: felis's color
        # glyphs must match its rendering within dev/color-reference/compare.py's
        # bounds. Rendered here rather than committed as images, so a face or
        # size change needs no regenerated binaries. The test font's list leaves
        # out the glyphs cairo crashes on (178, 179) or never finishes (194-204),
        # which cargo tests cover, and three kinds cairo cannot judge at these
        # bounds. Glyphs whose abutting opposite-winding contours split a pixel
        # (169, and 177, 180, 209-212 at some sizes): felis's coverage matches
        # FreeType's gray raster, which cancels them within the pixel, where cairo
        # fills COLR layers with its own per-sample nonzero filler. Sweeps: cairo
        # draws them as a mesh of Bézier patches, whose hard edges land up to a
        # pixel from felis's pixel-center samples. And 11, 97, 98, where at one
        # size a single pixel center sits on a repeat's wrap or a cone's edge.
        color-reference =
          let
            craneLib = inputs.crane.mkLib pkgs;
            args = config.packages.felis.commonArgs // {
              pname = "felis-color-reference";
              cargoExtraArgs = "--locked -p felis-shaping --features testing";
            };
            felisReference = craneLib.mkCargoDerivation (
              args
              // {
                cargoArtifacts = craneLib.buildDepsOnly args;
                buildPhaseCargoCommand = "cargoWithProfile build ${args.cargoExtraArgs} --example color_reference";
                installPhaseCommand = "install -Dm755 target/release/examples/color_reference $out/bin/color_reference";
              }
            );
            testGlyphs = toString (
              [
                8
                9
                10
              ]
              ++ pkgs.lib.range 84 96
              ++ pkgs.lib.range 99 151
              ++ pkgs.lib.range 154 160
              ++ [
                166
                167
                182
                183
                185
                186
                188
                189
                191
                192
              ]
              ++ pkgs.lib.range 205 208
              ++ pkgs.lib.range 213 220
            );
          in
          pkgs.runCommandCC "felis-color-reference"
            {
              nativeBuildInputs = [
                pkgs.pkg-config
                (pkgs.python3.withPackages (ps: [ ps.fonttools ]))
              ];
              buildInputs = [
                pkgs.cairo
                pkgs.freetype
              ];
            }
            ''
              cc -O2 -rdynamic -o cairo_reference ${./color-reference/cairo_reference.c} \
                $(pkg-config --cflags --libs cairo freetype2) -ldl -lm
              v1_glyphs=$(python3 -c 'import sys; from fontTools.ttLib import TTFont; f = TTFont(sys.argv[1]); print(*(f.getGlyphID(r.BaseGlyph) for r in f["COLR"].table.BaseGlyphList.BaseGlyphPaintRecord))' \
                ${testFonts}/share/colrv1/FelisColrV1Probe.ttf)
              compare() {
                label=$1 font=$2
                shift 2
                for px in 10 13 16 24 32 48 100; do
                  ${felisReference}/bin/color_reference "$font" $px felis-$label-$px "$@"
                  mkdir cairo-$label-$px
                  ./cairo_reference "$font" $px cairo-$label-$px "$@"
                  python3 ${./color-reference/compare.py} felis-$label-$px cairo-$label-$px "$label $px"
                done
              }
              compare colr-v0 ${testFonts}/share/color-probe/FelisColrProbe.ttf $(seq 1 12)
              compare noto-v1 ${testFonts}/share/colrv1/FelisColrV1Probe.ttf $v1_glyphs
              compare test-glyphs ${testFonts}/share/colrv1/test_glyphs-glyf_colr_1.ttf ${testGlyphs}
              touch $out
            '';
      };

      treefmt = {
        projectRootFile = "flake.nix";
        # The pre-commit check already runs this wrapper through its treefmt hook.
        flakeCheck = false;
        # Excluded so rustfmt does not desync committed prost output from buf codegen.
        settings.global.excludes = [
          "crates/felis-protocol/src/generated/**"
        ];
        programs.nixfmt.enable = true;
        programs.rustfmt = {
          enable = true;
          package = rustToolchain;
          edition = "2024";
        };
        settings.formatter.rustfmt.options = [
          "--config"
          "newline_style=Unix"
        ];
        programs.taplo.enable = true;
        programs.buf.enable = true;
        # ruff-format over black: faster and avoids introducing a separate toolchain for tools/*.py.
        programs.ruff-format.enable = true;
        settings.formatter.oxfmt = {
          command = "${pkgs.oxfmt}/bin/oxfmt";
          options = [
            "--config"
            (builtins.toFile "oxfmtrc.json" (
              builtins.toJSON {
                printWidth = 120;
                proseWrap = "always";
                # Fenced examples are hand-formatted: config.md aligns its TOML by column.
                embeddedLanguageFormatting = "off";
              }
            ))
            "--write"
          ];
          includes = [ "*.md" ];
        };
      };

      pre-commit.settings = {
        package = pkgs.prek;
        hooks = {
          treefmt.enable = true;
          check-merge-conflicts.enable = true;
          buf-lint = {
            enable = true;
            name = "buf lint";
            description = "lint the IPC wire schema (felis.proto)";
            entry = toString (
              pkgs.writeShellScript "felis-buf-lint" ''
                cd crates/felis-protocol
                exec ${pkgs.buf}/bin/buf lint
              ''
            );
            files = "\\.proto$";
            pass_filenames = false;
          };
          # Exits 0 when outside a git repo because `nix flake check` evaluates in a store copy without `.git`.
          buf-breaking = {
            enable = true;
            name = "buf breaking";
            description = "warn on a wire-incompatible felis.proto change vs HEAD (the CI gate is `just proto-compat`; see proto/BREAKING.md for an intended break)";
            entry = toString (
              pkgs.writeShellScript "felis-buf-breaking" ''
                ${pkgs.git}/bin/git rev-parse --is-inside-work-tree >/dev/null 2>&1 || exit 0
                exec ${pkgs.buf}/bin/buf breaking crates/felis-protocol --against '.git#ref=HEAD'
              ''
            );
            files = "\\.proto$";
            pass_filenames = false;
          };
          # Regenerating in a hook rather than a CI job: git-hooks.nix runs every
          # hook under `nix flake check` against a committed scratch repo, so one
          # definition gates both the commit and CI, and a stale committed copy
          # shows up as a hook-modified file. No network is involved: buf.yaml has
          # no BSR dependencies and buf.gen.yaml drives a local plugin.
          buf-generate = {
            enable = true;
            name = "buf generate";
            description = "regenerate the prost wire types; fails when the committed copy is stale (`just proto`)";
            entry = toString (
              pkgs.writeShellScript "felis-buf-generate" ''
                export PATH=${pkgs.lib.makeBinPath [ pkgs.protoc-gen-prost ]}:$PATH
                cd crates/felis-protocol
                exec ${pkgs.buf}/bin/buf generate
              ''
            );
            # buf.gen.yaml joins the schema: a plugin or option change drifts the output too.
            files = "(\\.proto|buf\\.gen\\.yaml)$";
            pass_filenames = false;
          };
          schema-meta = {
            enable = true;
            name = "schema metadata";
            description = "regenerate felis-protocol's src/schema_meta.rs from felis.proto's options; fails when the committed copy is stale (`just proto`)";
            entry = toString (
              pkgs.writeShellScript "felis-schema-meta" ''
                export PATH=${
                  pkgs.lib.makeBinPath [
                    pkgs.buf
                    rustToolchain
                  ]
                }:$PATH
                exec ${pkgs.python3}/bin/python3 tools/proto/schema_meta.py
              ''
            );
            files = "(\\.proto|tools/proto/schema_meta\\.py)$";
            pass_filenames = false;
          };
          # Added lines of the staged diff, not a whole-tree lint: the
          # committed tree carries hits the norms postdate, and gating the
          # whole tree would force a cleanup commit before anyone could
          # commit anything. Not a Rust lint either: the subject is prose,
          # in Markdown as much as in comments, and these are the findings
          # the review panel kept reporting by hand.
          prose-check = {
            enable = true;
            name = "prose check";
            description = "mechanical felis prose norms on added lines (`just prose-check`)";
            entry = toString (
              pkgs.writeShellScript "felis-prose-check" ''
                exec ${pkgs.python3}/bin/python3 tools/prose_check.py "$@"
              ''
            );
            files = "^(docs/.*\\.md|skills/.*\\.md|\\.agents/skills/.*\\.md|\\.claude/skills/.*\\.md|[^/]*\\.md|crates/.*\\.rs|proto/.*\\.proto|\\.forgejo/.*\\.ya?ml)$";
            pass_filenames = true;
          };
          lychee = {
            enable = true;
            files = "^docs/.*\\.md$";
            pass_filenames = false;
            extraPackages = [ pkgs.cacert ];
            settings.flags = "--offline --no-progress 'docs/**/*.md'";
          };
          skill-check = {
            enable = true;
            name = "skill frontmatter check";
            description = "validate SKILL.md YAML frontmatter and required metadata";
            entry = toString (
              pkgs.writeShellScript "felis-skill-check" ''
                export PATH=${pkgs.lib.makeBinPath [ pkgs.yq-go ]}:$PATH
                exec ${pkgs.python3}/bin/python3 tools/skill_check.py "$@"
              ''
            );
            files = "^(\\.agents/skills|skills)/.*/SKILL\\.md$";
            pass_filenames = true;
          };
          changelog-entries = {
            enable = true;
            name = "changelog entries";
            description = "refuse a misplaced or malformed changelog.d entry (`just changelog-preview`)";
            entry = toString (
              pkgs.writeShellScript "felis-changelog-entries" ''
                exec ${pkgs.python3}/bin/python3 tools/release/changelog.py preview
              ''
            );
            files = "^(changelog\\.d/|tools/release/changelog\\.py$)";
            pass_filenames = false;
          };
          unicode-tables = {
            enable = true;
            name = "unicode tables";
            description = "regenerate the Unicode property tables; fails when the committed copy is stale (`just unicode-tables`)";
            entry = toString (
              pkgs.writeShellScript "felis-unicode-tables" ''
                exec ${pkgs.python3}/bin/python3 tools/unicode/gen_tables.py ${ucd}
              ''
            );
            files = "^(dev/flake-module\\.nix|tools/unicode/gen_tables\\.py|crates/felis-grid/src/uax29/tables\\.rs|crates/felis-shaping/src/presentation/tables\\.rs)$";
            pass_filenames = false;
          };
          terminfo = {
            enable = true;
            name = "terminfo";
            description = "compare the embedded compiled entry with felis.terminfo; fails when it is stale (`just terminfo`)";
            entry = toString (
              pkgs.writeShellScript "felis-terminfo-check" ''
                export PATH=${
                  pkgs.lib.makeBinPath [
                    pkgs.ncurses
                    pkgs.coreutils
                    pkgs.diffutils
                    pkgs.findutils
                    pkgs.gawk
                    pkgs.gnugrep
                  ]
                }:$PATH
                exec ${pkgs.bash}/bin/bash nix/check-terminfo.sh \
                  crates/felis-daemon/terminfo/felis.terminfo crates/felis-daemon/terminfo/xterm-felis
              ''
            );
            files = "^(crates/felis-daemon/terminfo/|nix/(check|compile)-terminfo\\.sh$)";
            pass_filenames = false;
          };
          prose-check-tests = {
            enable = true;
            name = "prose check tests";
            description = "exercise every prose rule against its fixture when the checker changes";
            entry = toString (
              pkgs.writeShellScript "felis-prose-check-tests" ''
                exec ${toolsPython}/bin/python3 -m pytest -q tools/prose_check_test.py
              ''
            );
            files = "^tools/prose_check(_test)?\\.py$";
            pass_filenames = false;
          };
        };
      };

      legacyPackages = pkgs.lib.optionalAttrs (system == "x86_64-linux") { inherit kani; };

      devShells = {
        default = pkgs.mkShell {
          packages = [
            rustToolchain
          ]
          ++ devTools
          ++ runtimeLibs;
          shellHook = ''
            ${config.pre-commit.installationScript}
            export LD_LIBRARY_PATH=${pkgs.lib.makeLibraryPath runtimeLibs}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
            export PATH=./target/debug:$PATH
            export TERMINFO_DIRS=${felisTerminfo}/share/terminfo''${TERMINFO_DIRS:+:$TERMINFO_DIRS}
            # Shaping tests skip when unset so builds outside Nix stay green.
            export FELIS_TEST_FONT_DIR=${testFonts}/share/fonts
            export FELIS_UCD_DIR=${ucd}
            ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isDarwin ''
              # Bundled LLVM tools link @rpath/libLLVM.dylib which fails to resolve during cargo release strip.
              export DYLD_FALLBACK_LIBRARY_PATH=${rustToolchain}/lib''${DYLD_FALLBACK_LIBRARY_PATH:+:$DYLD_FALLBACK_LIBRARY_PATH}
              # The fontconfig provider's tests dlopen libfontconfig, which macOS does not ship.
              export DYLD_FALLBACK_LIBRARY_PATH=$DYLD_FALLBACK_LIBRARY_PATH:${
                pkgs.lib.makeLibraryPath [ pkgs.fontconfig ]
              }
            ''}
            ${pkgs.lib.optionalString pkgs.stdenv.hostPlatform.isLinux ''
              # mold over BFD: every mutant pays a relink, so shorter link time
              # multiplies across the sweep. RUSTFLAGS here, not
              # .cargo/config.toml, so builds outside this shell keep the
              # default linker.
              export RUSTFLAGS="''${RUSTFLAGS:+$RUSTFLAGS }-C link-arg=-fuse-ld=mold"
            ''}
          '';
        };

        # Kept separate from default shell so mingw cc does not shadow the native C toolchain.
        windows = pkgs.mkShell {
          packages = [
            windowsRustToolchain
            pkgs.just
            pkgs.cargo-xwin
            pkgs.pkgsCross.mingwW64.stdenv.cc
          ];
          shellHook = ''
            export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-cc
          '';
        };

        # Verifies build against MSRV to catch accidental use of newer language or std features.
        msrv = pkgs.mkShell {
          packages = [
            msrvToolchain
            pkgs.pkg-config
            pkgs.cargo-nextest
          ]
          ++ runtimeLibs;
          shellHook = ''
            export LD_LIBRARY_PATH=${pkgs.lib.makeLibraryPath runtimeLibs}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
          '';
        };

        # Pins tools for publishing to binary cache and the release page; niks3-action post-build hook missed pre-built smoke artifacts.
        publish = pkgs.mkShell {
          packages = [
            pkgs.niks3
            pkgs.curl
            pkgs.jq
            toolsPython
          ];
        };
      }
      // pkgs.lib.optionalAttrs pkgs.stdenv.hostPlatform.isLinux {
        # Xvfb over Wayland: avoids compositor setup (seats/renderers); winit falls back to X11 when DISPLAY is set.
        # VK_DRIVER_FILES pins Lavapipe explicitly even if the host runner has a GPU driver.
        smoke = pkgs.mkShell {
          packages = [ pkgs.xvfb-run ];
          # LD_LIBRARY_PATH for the unwrapped cargo binaries a PR smoke drives;
          # the package's wrapper prefixes its own.
          shellHook = ''
            export LD_LIBRARY_PATH=${pkgs.lib.makeLibraryPath runtimeLibs}''${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}
            export VK_DRIVER_FILES=${pkgs.mesa}/share/vulkan/icd.d/lvp_icd.${pkgs.stdenv.hostPlatform.parsed.cpu.name}.json
          '';
        };
      }
      // pkgs.lib.optionalAttrs (system == "x86_64-linux") {
        kani = pkgs.mkShell {
          packages = [
            kani
            kani.toolchain
            pkgs.pkg-config
          ];
        };
      };
    };
}
