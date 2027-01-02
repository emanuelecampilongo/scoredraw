# Read and navigate

[← User guide](README.md)

## Choose the shortest route back to a passage

| Situation | Use |
| --- | --- |
| You know the PDF page number or recognise the page by sight | **View → Go to page** (**Ctrl+G**); enter the number or select its thumbnail. |
| You return to the same point in every rehearsal | **View → Bookmarks** (**Ctrl+B**); use a named destination. |
| You're switching between a piano-vocal score and a full score | Open each as its own PDF tab. |
| You want to follow a whole programme in order | Open a [setlist](practice.md) instead of arranging your tabs as a programme. |

## Find a recent file or a page

On Home, type part of the filename into **Search recent PDFs**. In **View → Go to page**, enter a PDF page number or pick a thumbnail. In a setlist entry with a page range, the thumbnails and number field are limited to that range. **Ctrl+F** focuses the search field on Home or in the page chooser; it does not search for words in the score.

## Turn pages and zoom

Use the on-screen arrows, Left/Right, or Page Up/Page Down to turn pages. Space moves forward. On a touch screen use a page swipe in **Browse** mode; edge taps can also turn pages when enabled in **Edit → Settings → Edge tap**.

Pinch with two fingers on a touch screen or hold Ctrl while rolling the mouse wheel to zoom around a point. Use **Browse** to pan rather than writing on the score. **View → Fit page** or **Ctrl+0** returns to the full page; **View → Full screen** (**F11**) gives the score more room. Use **+** and **−** to zoom in steps, or select the zoom percentage in the bottom controls to open a slider. With a mouse, you can also hold the middle button and drag a zoomed page.

> [!TIP]
> If you're jumping to a cue from a paper part, use the PDF page position, not necessarily the printed page number. If you don't know the position, the thumbnails are usually quicker.

## Organize the pages of a PDF

Open a standalone PDF, then choose **Edit → Edit PDF** (or the **Edit PDF** button in **Go to page**). The familiar thumbnail grid now allows editing. Use the small selection squares for multi-select on touch; Ctrl-click toggles on a mouse, and Shift-click extends a range. Drag the move handle of a selected thumbnail to a new gap. Scroll normally on the rest of the grid.

Use **Add → Blank page** to insert a blank A4 page or **Add → Import from PDF** to import pages from another PDF (all pages are inserted after the last selection, or at the end if none is selected). The imported page names are shown until the new PDF is saved. Select pages, then use **Rotate** to choose 90° left or right, **Duplicate**, or **Delete**; at least one page must remain. Use the Undo and Redo arrow buttons beside the page-editing tools, or press Ctrl+Z and Ctrl+Y. These controls reverse changes in the current page-editing session before you apply them. Ctrl+A selects all pages. The main menus and document tabs are disabled while editing pages; the window controls remain available. **Exit** (×), Escape or closing the window prompts you to apply and save, discard page changes, or cancel if the page structure has changed. **Apply and save** (Ctrl+S) asks before atomically updating the original and returning to the score.

<img src="images/11-page-organizer.png" width="800" alt="ScoreDraw Edit PDF organizer showing thumbnail selection and page-editing tools">

If you duplicate a bookmarked page and move the copy ahead of the original, the bookmark still opens the original. To check the destination after **Apply and save**, open **Bookmarks** and select that bookmark.

ScoreDraw keeps annotations, including ordinary PDF annotations, attached to their physical pages. Links and bookmarks continue to point to moved pages; an edit is refused if deleting a page would leave a destination dangling. PDFs with protected, signed, tagged, form or unsupported document structures are refused rather than silently altered. For safety, close other open tabs containing the document and remove saved setlist page ranges referring to it (or use a separate copy). Quarter-turn rotation of an editable staff annotation is refused rather than changing its meaning.

## Build a small cue map

1. Open the page where the first scene starts and choose **View → Bookmarks**. Use **+ → At the end** to create *Act I*.
2. Find an entrance in that act. In the bookmark panel select *Act I*, then choose **+ → As a sub-bookmark of “Act I”** where available. Name the new bookmark *Entrance* and confirm the page. If selecting *Act I* changed the displayed page, enter the entrance’s PDF page number explicitly.
3. Use the arrow beside *Act I* to fold or unfold its cues. Select *Entrance* to test the destination.
4. Use the pencil to rename or retarget a selected bookmark and the bin to remove it. The **+** menu keeps the bookmark list visible and also offers **At the beginning** and, when there is a selection, **After “Act I”**. Select **File → Save** when you've finished; a bookmark-only edit is still an unsaved change.

<img src="images/04-bookmarks.png" width="760" alt="ScoreDraw showing a bookmark list with named page destinations">

**What you should see:** while ScoreDraw reads the bookmarks, a circular loading indicator appears with a short message. It disappears when the bookmarks are ready, and the panel stays visible. An act can stay visible even when its cues are folded away, so the list remains scannable. The list uses the available window height. If more bookmarks fit beyond the visible area, use the mouse wheel, swipe the list, or drag its scrollbar to reach them.

## Work with several PDFs

<img src="images/09-tabs-session.png" width="800" alt="ScoreDraw's top bar with multiple PDF tabs and the document menu">

1. Open another PDF from **File → Open PDF** (**Ctrl+O**). Select either tab to go back and forth. **Ctrl+Tab** and **Ctrl+Shift+Tab** cycle through open tabs.
2. Scroll the tab strip or use the document dropdown when the tabs don't fit. Drag tabs to reorder them; on a touch screen, hold for about a quarter second before dragging. With a mouse, start the drag directly. A short tap or click switches tabs without starting a drag.
3. Choose **File → Close tab** (**Ctrl+W**) or drag the tab down to the bin. You can also middle-click the desired tab, or right-click it and choose **Close tab**. All of these actions use the same save/discard decision if you made changes. The bin does **not** delete the PDF.

**Go back to the same workspace:** **File → Go to Home** leaves your tabs open. On Home, **Resume session** displays the active tab title and document count, then returns to that live workspace or restores a stored session. With neither, it is disabled.

**Open a PDF from Windows:** if ScoreDraw is running, it reuses an existing standalone tab for the same file or opens another tab. A score used in a setlist can still be opened as its own tab. If ScoreDraw is closed and there is a stored session, opening a PDF from Windows restores that session before revealing or adding the requested PDF. **Recent PDFs** in Home follows a separate first-page/last-page [setting](troubleshooting.md#settings-at-a-glance).

Next: [Annotate a score](annotations.md) · [Save, share, and recover](saving.md)
