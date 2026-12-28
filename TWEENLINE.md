# Tweenline
A keyframe video editor for PC, written in Rust (no third-party crates).
The editor screen (HTML/JavaScript) opens in your browser; Rust runs it and drives FFmpeg.

## Install (Windows 10 or 11)
Unzip, then double-click `install.bat`. It asks before installing anything that is missing (Rust, FFmpeg),
builds `tweenline.exe`, adds desktop and Start menu shortcuts and opens the app.
The first run downloads several hundred MB.

## Graphs
The Graphs button shows value over time for every movement and effect of the selected layer.
Double-click to add a keyframe, drag to move it, right-click to delete it; click a keyframe to set its easing.

Graphs in the right panel: click the ∿ button (or the name) beside any setting, or click a shape or
text in the preview and choose a graph. Right-click a clip or layer name for the same menu.

## Dead frames
The Dead frames button scans video clips for frozen and black frames, and the timeline for empty gaps.
Results are marked in red; click one to jump there. "Remove" cuts them out of the clips (Undo restores).
Footage that is meant to hold still is also reported as frozen, so check the list before removing.

## Nulls, adjustment layers and 3D
Null: an invisible control layer. Set it as another layer's Parent to move them together (the child's
position is then measured from the null). Adjustment: its effects and mask apply to everything below it.
3D: move on X, Y, Z and rotate on all axes; drag the X/Y/Z handles on the preview. Add a camera to fly
through the scene ("Add orbit rig" swings it around). Set "3D layer" to off to pin a title to the screen.
Neighbouring 3D layers are drawn far to near; planes that cross each other are not sliced.

## Text
Text layers have fonts (installed or from a file), styles, gradient, outline, background box and an
animator (in, out, loop; by letters, words or lines). For Hindi and other joined scripts, animate by
words or lines. A font loaded from a file must be loaded again after reopening a project.

## Get the .exe without installing Rust
Put the contents of this folder in a GitHub repository, open its Actions tab, run "Build Windows exe"
and download the `tweenline-windows` artifact. FFmpeg is still needed on the PC (or put `ffmpeg.exe` beside `tweenline.exe`).

Projects are stored in `%LOCALAPPDATA%\Tweenline\projects`.

## Use
- Add media, text or shapes. Drag clips on the timeline; drag on the preview to move the selected layer.
- Click the diamond beside a property to add a keyframe, move the playhead, change the value.
- Space = play/pause, arrows = step a frame, Delete = remove layer.
- Projects save inside the app (every few seconds, or Ctrl+S) with copies of their media. Home lists them.
- Keep the window in front while exporting for best speed.

## More
Keyframed effects, blend modes, masks, motion blur, fades, speed ramps (ramped clips are silent),
smooth slow motion and stabilise (FFmpeg), easing graph editor, formulas, groups, 2.5D camera with
depth of field, undo/redo.

## Not included
Roto brush, motion tracking, 3D camera tracking, puppet pins, 2D rigging, 3D text.
