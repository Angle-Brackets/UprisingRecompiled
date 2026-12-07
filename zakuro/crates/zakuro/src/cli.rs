//! command line parsing.

use zakuro_gpu::RendererKind;

#[derive(Debug, Clone, Default)]
pub struct Options {
    /// the game to start, none to open the library.
    pub rom: Option<String>,
    /// the settings' choice when not given.
    pub renderer: Option<RendererKind>,
    /// window scale relative to the console's 400x480 combined screens, the
    /// settings' when not given.
    pub scale: Option<u32>,
    /// internal 3D rendering resolution scale (`1..=16`), the settings' when not given.
    pub resolution: Option<u32>,
    /// run without a window for this many frames, then report.
    pub headless: Option<u64>,
    pub profile: bool,
    pub new3ds: bool,
    /// skip loading a ROM entirely and just paint both screens solid colors.
    pub test_pattern: bool,
    /// a library of recompiled code for the title, or a directory of them.
    pub recompiled: Option<String>,
    /// draw on the host GPU rather than in software, the settings' choice
    /// when not given.
    pub hardware_rasterizer: Option<bool>,
    /// where saves, cache, and settings live, instead of the usual place.
    pub data: Option<String>,
    /// force Portable / Local mode (`<exe_dir>/portable/`) for this launch.
    pub portable: bool,
    /// interpret everything, whatever recompiled code there is.
    pub interpreter: bool,
    /// play no sound.
    pub mute: bool,
    /// write the game's icon to this .ico file and quit.
    pub save_icon: Option<String>,
    /// recompile / build the AOT cache for the ROM and exit without opening a window.
    pub compile_only: bool,
}

const USAGE: &str = "\
zakuro - a high-level-emulation Nintendo 3DS emulator

usage: zakuro [rom.3ds|.cci|.cia|.cxi] [options]
       zakuro --rom <path> [options]

Without a game it opens the library, the games in a folder you pick. The
options below override the settings for this run.

options:
  --rom <path>                     ROM file to load (.3ds, .cci, .zcci, .cia, .cxi);
                                   loads in place and runs AOT recompilation if needed
  --compile-only                   run the AOT recompilation/cache phase for the ROM
                                   and exit without opening a window
  --renderer <vulkan|gl|software>  presentation backend (default: vulkan,
                                   or gl where Vulkan does not start)
  --rasterizer <hardware|software> where the 3D is drawn (default: hardware,
                                   the host GPU through Vulkan, or software
                                   where that does not start)
  --scale <n>                      window scale factor (default: 2)
  --resolution <1-16>              internal 3D resolution scale (up to 16x = 6400x3840)
  (Esc opens the menu over a game, F1 pauses, F11 goes fullscreen)
  --headless <frames>              run without a window and print a report
  --new3ds                         emulate a New 3DS
  --profile                        collect a sampling profile and print it
  --recompiled <path>              run code 3dsrecomp built for the title, a
                                   library or a directory holding <title id>.so
                                   (.dll on Windows, default: the one 3dsrecomp
                                   build installed for it, in the system's
                                   place for data, ~/.local/share/3dsrecomp or
                                   %APPDATA%\\3dsrecomp)
  --interpreter                    interpret everything, even with recompiled
                                   code around
  --mute                           play no sound
  --save-icon <file.ico>           write the game's icon as a Windows icon
                                   file and quit, for a port to carry
  --portable                       keep all game data, saves, cache, and
                                   settings in a portable/ folder next to the
                                   app (Portable / Local mode)
  --data <dir>                     where saves, cache, and settings live
                                   (default: the system's place for data,
                                   ~/.local/share/zakuro or %APPDATA%\\zakuro)
  -h, --help                       show this message

The system font cannot be generated: put a dump at sysdata/shared_font.bin, in
the working directory or where saves live, for titles that render text with it.
";

pub fn parse() -> Result<Options, String> {
    parse_from(std::env::args().skip(1))
}

fn parse_from<I>(iter: I) -> Result<Options, String>
where
    I: IntoIterator<Item = String>,
{
    let mut rom = None;
    let mut options = Options {
        rom: None,
        renderer: None,
        scale: None,
        resolution: None,
        headless: None,
        profile: false,
        new3ds: false,
        test_pattern: false,
        recompiled: None,
        hardware_rasterizer: None,
        data: None,
        portable: false,
        interpreter: false,
        mute: false,
        save_icon: None,
        compile_only: false,
    };

    let mut args = iter.into_iter();
    while let Some(arg) = args.next() {
        if let Some(value) = arg.strip_prefix("--rom=") {
            if value.is_empty() {
                return Err("--rom needs a path".to_owned());
            }
            rom = Some(value.to_owned());
            continue;
        }
        match arg.as_str() {
            "-h" | "--help" => {
                print!("{USAGE}");
                std::process::exit(0);
            }
            "--rom" => {
                let value = args.next().ok_or("--rom needs a path")?;
                if value.is_empty() {
                    return Err("--rom needs a path".to_owned());
                }
                rom = Some(value);
            }
            "--compile-only" => options.compile_only = true,
            "--renderer" => {
                let value = args.next().ok_or("--renderer needs a value")?;
                options.renderer = Some(
                    RendererKind::parse(&value).ok_or_else(|| format!("unknown renderer '{value}'"))?,
                );
            }
            "--scale" => {
                let value = args.next().ok_or("--scale needs a value")?;
                options.scale = Some(value.parse().map_err(|_| format!("'{value}' is not a scale"))?);
            }
            "--resolution" => {
                let value = args.next().ok_or("--resolution needs a value")?;
                let res: u32 = value.parse().map_err(|_| format!("'{value}' is not a resolution"))?;
                options.resolution = Some(res.clamp(1, zakuro_gpu::MAX_SCALE));
            }
            "--headless" => {
                let value = args.next().ok_or("--headless needs a frame count")?;
                options.headless = Some(
                    value
                        .parse()
                        .map_err(|_| format!("'{value}' is not a frame count"))?,
                );
            }
            "--new3ds" => options.new3ds = true,
            "--rasterizer" => {
                let value = args.next().ok_or("--rasterizer needs a value")?;
                options.hardware_rasterizer = Some(match value.as_str() {
                    "hardware" | "vulkan" | "gpu" => true,
                    "software" | "cpu" => false,
                    other => return Err(format!("unknown rasterizer '{other}'")),
                });
            }
            "--recompiled" => {
                options.recompiled = Some(args.next().ok_or("--recompiled needs a path")?);
            }
            "--data" => {
                options.data = Some(args.next().ok_or("--data needs a directory")?);
            }
            "--portable" => options.portable = true,
            "--save-icon" => {
                options.save_icon = Some(args.next().ok_or("--save-icon needs a file")?);
            }
            "--interpreter" => options.interpreter = true,
            "--mute" => options.mute = true,
            "--profile" => options.profile = true,
            "--test-pattern" => options.test_pattern = true,
            other if other.starts_with('-') => {
                return Err(format!("unknown option '{other}'"));
            }
            path => rom = Some(path.to_owned()),
        }
    }

    options.rom = rom;
    if options.headless.is_some() && options.rom.is_none() && !options.test_pattern {
        print!("{USAGE}");
        return Err("--headless needs a game".to_owned());
    }
    Ok(options)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_slice(args: &[&str]) -> Result<Options, String> {
        parse_from(args.iter().map(|s| (*s).to_owned()))
    }

    #[test]
    fn parses_rom_flag_equals_and_positional() {
        let a = parse_slice(&["--rom", "/games/kiu.cci"]).unwrap();
        assert_eq!(a.rom.as_deref(), Some("/games/kiu.cci"));
        assert!(!a.compile_only);

        let b = parse_slice(&["--rom=/games/kiu.3ds", "--compile-only"]).unwrap();
        assert_eq!(b.rom.as_deref(), Some("/games/kiu.3ds"));
        assert!(b.compile_only);

        let c = parse_slice(&["/games/kiu.cia", "--mute"]).unwrap();
        assert_eq!(c.rom.as_deref(), Some("/games/kiu.cia"));
        assert!(c.mute);

        assert!(parse_slice(&["--rom"]).is_err());
        assert!(parse_slice(&["--rom="]).is_err());
    }
}
