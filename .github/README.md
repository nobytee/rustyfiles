# rustyfiles with a 3D preview

> [!IMPORTANT]
> **This is an unofficial fork.** [rustyfiles](https://github.com/gelenmedya/rustyfiles) is made by
> [Özer Güzel (gelenmedya)](https://github.com/gelenmedya), who has no part in this fork. For the file manager itself, its downloads and
> its help, go to the [original](https://github.com/gelenmedya/rustyfiles). There are no downloads here, and those of the original do not
> have what is described below.

Click on a 3D file and it is there, in the preview pane: turn it with the mouse, zoom with the wheel.

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="3d-dark.png">
  <img alt="A folder with three 3D files; the preview pane shows a gear painted with two filaments" src="3d-light.png" width="100%">
</picture>

## What it adds

- **A 3D preview** for STL, OBJ, 3MF, PLY, OFF, AMF, glTF, DAE, 3DS, FBX, STEP, Blender files and G-code, in the preview pane and in
  DirectLook (<kbd>Space</kbd>). [Rusty3D](https://github.com/nobytee/Rusty3D) reads and draws them; its page says what is read of each
  format and what is not.
- **Colours**, also those painted in Bambu Studio, OrcaSlicer or PrusaSlicer. When a file has only the numbers of its filaments, a click on
  a number gives it a colour, and every file shows it from then on.
- **3D view or source**: a button switches to the text in the file. Another one says which axis is up.
- **No reading ahead.** A model is read when it is selected and not by being in a list. Selecting another file, or <kbd>Esc</kbd>, stops
  it at once.
- **A switch**: Settings › Files › Preview pane › *3D models in the preview*. Off, the pane shows only the icon of a model, or its
  text.

Everything else is as in the original; its readme is [here](../README.md).

## Building it

You need [Rust](https://rustup.rs) and, on Windows, the Visual Studio Build Tools with "Desktop development with C++".

```sh
git clone https://github.com/nobytee/rustyfiles
cd rustyfiles
cargo build --release -p rf-app -p rf-dialog
```

The program is `target/release/rustyfiles.exe`. If the original is installed and running, a second one only hands its folder over to it.
To try this one beside it, with settings of its own, start it from PowerShell so:

```powershell
$env:RUSTYFILES_MULTI_INSTANCE = "1"
$env:RUSTYFILES_CONFIG_DIR = "$env:LOCALAPPDATA\Rusty3D\rustyfiles"
.\target\release\rustyfiles.exe
```

It is tried on Windows 11 (x64). For Linux it compiles, but nobody has looked at it there. The macOS app does not have the 3D preview.

### Working on Rusty3D at the same time

`Cargo.toml` names one fixed commit of Rusty3D. To build with a copy in the folder beside this one instead:

```sh
cargo build -p rf-app --config 'patch."https://github.com/nobytee/Rusty3D".rf-mesh.path="../engine"'
```

(This changes `Cargo.lock`; do not commit that.)

## Something is wrong

With the 3D preview: [here](https://github.com/nobytee/rustyfiles/issues), please, and not at the original. Note that the links inside the
program lead to the original. With anything else: see first whether the original has it too, and
[tell it there](https://github.com/gelenmedya/rustyfiles/issues).

## License

[MIT](../LICENSE), as the original. The name rustyfiles and the icon are those of the original project.
