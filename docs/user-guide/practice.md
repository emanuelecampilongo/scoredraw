# Prepare a rehearsal or performance

[← User guide](README.md)

**Goal:** gather the pieces you need today and move through them without searching folders during a rehearsal.

## 1. Make a setlist

1. Go to **Setlists** from Home or use **File → Setlists** (**Ctrl+L**).
2. Choose **New setlist** and name it for the event, for example *Rossini Rehearsal*.
3. Use **Add PDFs** to add the score files. Drag a score by its reorder handle with the mouse or a finger to put it in programme order. On touchscreens, swipe the body of a row to scroll instead of reordering.
4. Use the score row's **Page range** control to limit an entry to the pages you need, for example `17-24` for the overture or `84-92` for the Act I duet in the edition shown below. Leave it blank for the whole PDF. The underlying PDF is unchanged.
5. Use the pencil on a PDF row to assign an optional title for this entry only. Leave it empty to show the filename. The same PDF can have a different title in each programme, and changing the title never renames or edits the file.
6. Use **Placeholder +** to insert a piece for which you do not need a PDF (for example, *Orchestral intermezzo* with the note *Rest for 4 minutes*). Its title and optional text appear on a dashed virtual sheet. Each placeholder occupies one navigable page in the setlist and appears in **Go to page**. Use its pencil to edit it, drag it to reorder, or remove it like any other entry. No PDF, annotation sidecar or recent-file entry is created for a placeholder.
7. Choose **Open setlist**. To edit a currently open setlist, return to **Setlists**, change the entries, then choose **Update setlist**. The existing tab is updated rather than duplicated. When possible, the current score and physical PDF page are retained. If a removed score has unsaved annotations, it remains open in a separate tab so the edits are not lost. Turn pages using the normal controls. Use the score navigation controls to go to the previous or next piece. Moving between PDFs stays in the same setlist, so you do not need to reopen each file. A PDF may still take a moment to render on first access.

<img src="images/05-setlists.png" width="800" alt="ScoreDraw setlist editor showing custom titles, a placeholder and Update setlist">

**Check before you start:** open the first score, then move to the next one. If the next file or first page is wrong, correct the order or page range in the editor. If a PDF has moved, use the row's folder icon, **Relink PDF**. This changes the file path without losing the entry's place or saved page range. Check that the range still points to the right music if the replacement is a different edition.

> [!NOTE]
> A setlist references the original PDFs and may contain virtual placeholders; it does not combine them into one file. A placeholder is not a PDF, so PDF-specific editing and annotation tools do not apply to it. Removing an entry does not delete the PDF. **File → Save** updates the current score. **File → Make setlist changes permanent** can make permanent copies of the whole setlist when offered, or of just the current score. See [Save, share, and recover](saving.md).

## 2. Set a rehearsal tempo

1. With the score open, choose **Tools → Metronome** (**Ctrl+M**) or the radial-menu metronome.
2. Set the tempo. If you only know how the passage feels, tap **Tap Tempo** in rhythm, then adjust the reported BPM as needed.
3. Set the beats per bar in the expanded controls and choose **Start**. For a fast passage that isn't stable yet, pick a lower BPM, sing or play it accurately, then raise the tempo.
4. Keep the metronome compact when you need more space on the page. Expand it to adjust the tempo (30–300 BPM) or meter (1–12 beats per bar). Choose **Stop** or close the metronome card when you no longer need the click.

<img src="images/07-metronome.png" width="600" alt="ScoreDraw metronome controls with tempo and beat settings">

**What you should see:** the BPM remains visible and the beat display follows the pulse.

## 3. Check pitch without leaving the score

1. Choose **Tools → Tuner** (**Ctrl+T**) or the radial-menu tuner.
2. Choose **Start microphone** in the expanded tuner, then play or sing one sustained note near the microphone. Read the detected pitch and whether it is flat or sharp.
3. Check the **A4** reference before comparing instruments. Use the pencil by the displayed reference to open **Reference tuning** if your group uses a different value (400–480 Hz). When finished, stop the microphone or close the tuner card. A compact tuner takes less room; expand it again to see the full controls.
4. If the indication is unstable, use a steady note in a quiet room and check the Windows microphone settings.

<img src="images/08-tuner.png" width="600" alt="ScoreDraw tuner showing the pitch gauge and reference tuning">

Next: [Settings and troubleshooting](troubleshooting.md)
