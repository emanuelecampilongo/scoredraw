# Annotate a score

[← User guide](README.md)

**Goal:** add useful rehearsal marks without changing the printed music or losing the option to edit them later.

<img src="images/03-annotations.png" width="720" alt="Handwritten notes and highlights on a rehearsal score in ScoreDraw">

## Match the tool to the musical job

<img src="images/10-radial-close-up.png" width="365" alt="The radial menu open in ScoreDraw, with Pen, Highlight, Eraser, Select, Staff, More, Metronome and Tuner">

| Tool | A useful example |
| --- | --- |
| **Pen** | Write a breath mark, fingering or pronunciation note. A compatible pen can supply pressure to vary the stroke. |
| **Highlight** | Draw attention to an entrance or lyric with a translucent mark. |
| **Eraser** | Remove ScoreDraw marks without erasing the score underneath. |
| **Select** | Tap a rectangle or a drawn staff, then drag the shape to move it or drag a handle to resize it. Press **Delete**, choose **Edit → Delete selected object**, or use the bin on the selection to remove it. For marks saved in other PDF apps, see [compatibility below](#marks-made-in-other-pdf-apps). |
| **Staff** | Add blank staff lines in spare space for a reminder or an alternative line. |
| **More → Rectangle** | Box a cue or an ending you need to spot quickly. |
| **Browse** | Read or pan around the page without drawing. |

## Try a clean set of rehearsal marks

1. Select **Pen** in the radial menu. Open **Tools → Options · Pen** to adjust the pen’s colour, thickness or opacity. The menu names the active tool and offers only its applicable controls. Use a narrow stroke to place a breath mark above the line.
2. Switch to **Highlight** and choose a translucent style. Drag across the words or notes of the entrance.
3. Try **Staff** on an empty part of the score. Drag from the left end to the right end, then release to place it. If you misjudge the space, undo and draw it again.
4. Change to **Browse** and zoom in. Check that you can still read text and notes beneath the marks.

> [!TIP]
> **Ctrl+Z** and **Ctrl+Y** undo and redo available editing actions. If the note you wrote is hard to read, first fix its thickness or colour; zoom is helpful for reviewing, not for making a crowded mark legible on a full page.

## Keep a colour and style ready

With **Pen** or **Highlight** active, open its options. Pick a swatch or choose **Custom color…**, then set the thickness and opacity. Under **Favorites**, choose **Add to favorites** to store the combination for that tool. Select the favorite to use it again, or use its bin to remove the preset. Removing a favorite does not remove marks you have already made.

A compatible pen can switch to **Eraser** when you use its eraser end or barrel button. If your pen does not send that signal, select **Eraser** from the radial menu instead.

## Show, hide or remove ScoreDraw marks

| What you intend | Command and result |
| --- | --- |
| See the printed score for a moment | **Edit → Annotations → Hide ScoreDraw annotations**. This changes only what ScoreDraw displays. Choose **Show ScoreDraw annotations** to bring them back. |
| Start one page again | **Edit → Annotations → Delete annotations → Current page**. This clears editable marks on the page, including supported PDF annotations. Use **File → Save** if you want to update the PDF. |
| Remove all ScoreDraw annotations from the file | **Edit → Annotations → Delete annotations → Entire PDF**. Confirmation updates the current PDF directly. This targets ScoreDraw marks, not external comments, links or form fields. |

> [!WARNING]
> The **Entire PDF** delete action cannot be undone. ScoreDraw also cannot hide or erase marks that have already been made permanent, because they are part of the page content.

## Marks made in other PDF apps

ScoreDraw can edit compatible PDF ink strokes and filled rectangles. Use the eraser on an imported ink stroke, or **Select** to move or delete an imported rectangle. For some marks with more complex appearances, such as a highlight blended with the page or a rectangle with a separate border and fill, **Select** offers move and delete without converting their appearance to ScoreDraw ink. These marks do not show resize handles or style controls. During a drag, the selection outline moves first; the mark catches up when you release. **Undo** and **Redo** work on these edits.

For example, compatible pen, highlighter and rectangle annotations saved in Drawboard PDF can be selected, moved or deleted in ScoreDraw. ScoreDraw marks saved as editable annotations can also be edited in Drawboard PDF; when you reopen the file in ScoreDraw, supported externally revised marks retain their updated PDF appearance. Some highlights and grouped pen strokes are treated as a single selectable object rather than individual eraser-editable strokes. Select the object to move or delete it. Rotation in ScoreDraw and arbitrary external annotation styles are not supported by this workflow. Compatibility depends on the annotation's PDF appearance and is not guaranteed for every annotation or PDF application.

Unchanged annotations keep their original PDF appearance. Text highlights, comments, links, forms, locked or linked marks, and appearances ScoreDraw cannot safely edit remain in the PDF as before. Complex PDF appearances are left visible but not editable in files larger than 64 MiB. **Hide ScoreDraw annotations** does not hide these native PDF appearances. **Entire PDF** deletion still targets only ScoreDraw annotations. To keep the source untouched, choose **Save as**.

Next: [Save, share, and recover](saving.md)
