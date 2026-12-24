<div align="center">

# Convertit

**Your everyday file toolkit. Entirely on your computer.**

Convert · Compress · Merge · Split · Rename

[![Windows build](https://github.com/TheAnalystAbdalrahman/Convertit/actions/workflows/windows.yml/badge.svg?branch=main)](https://github.com/TheAnalystAbdalrahman/Convertit/actions/workflows/windows.yml)
![Version](https://img.shields.io/badge/version-0.1.0-blue)
![Status](https://img.shields.io/badge/status-in%20development-orange)
![Platform](https://img.shields.io/badge/platform-Windows%20x64-0078D6)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-green)](LICENSE)

</div>

## Why

Converting, shrinking and renaming files shouldn't need a subscription, an account or an upload to someone else's server. Convertit is a free desktop app being built to do this everyday file work on your own computer. Today you can save the audio of MP4, MOV, MKV, WebM, M4A and WAV files as MP3, M4A, WAV or FLAC, or keep it as it is where the format allows, convert and shrink JPEG, PNG and WebP images, many files at a time, join MP4 and M4A files, or WAV files, into one in the order you choose, cut parts out of them by time, merge, split and slim down PDFs, rotate, delete or extract their pages, add a password to a PDF or remove one you know, remove the location or all personal data from photos, rename many files at once with undo, check files against SHA-256 checksums, find duplicate files and move the extra copies to the Recycle Bin, and pack files into a zip or unpack Zip and 7z archives. Converting video to MP4, saving a video's subtitles as text or burning them into the picture, converting HEIC and AVIF photos to JPEG, PNG or WebP, and making photos into one PDF under a size limit are built and tested, but not yet tried by hand in the app. It is the first in a series of free, open-source apps built to replace software people are used to paying for every month.

## Principles

- **Offline.** No account, no upload, no telemetry. Your files never leave your computer.
- **Safe.** Convert, Compress, Merge, Split, Pages, Passwords, Metadata, Tags and Archives never change the originals: they save a new file or folder next to them and never replace an existing one. Rename changes only the names of the files you chose, never takes the name of a file outside that batch, and can undo its last batch, leaving alone any file edited or moved since. Checksums only reads files. Duplicates moves files only to the Recycle Bin, where they can be restored, and never deletes a file permanently. It moves the copies you confirm, checks each one again just before it moves, and always keeps one copy of each file.
- **One workflow.** Tools designed to share the same steps: choose files, preview, run, check the result.
- **Free and open source.** No price and no subscription. The source is public on GitHub under the MIT licence.

## Status

**Version 0.1.0 · in development.** The desktop app opens with its Convert, Compress, Merge, Split, Pages, Passwords, Metadata, Rename, Checksums, Tags, Duplicates and Archives sections.

- **Convert.** Choose or drop MP4, MOV, MKV, WebM, M4A or WAV files and see each one's length and tracks. Convert them all at once into MP3, a smaller MP3, M4A at 128 kbit/s, 16-bit WAV or FLAC, or choose Keep original. Keep original copies the audio as it is, without re-encoding: AAC and ALAC into M4A, MP3 into MP3, FLAC into FLAC, and 8-bit or little-endian PCM, A-law, μ-law and WAV's ADPCM into WAV. Audio no such file can hold, such as AC-3, Opus or big-endian PCM, is converted instead (other PCM to FLAC, the rest to MP3), and the result says so.
- **Images.** Choose or drop JPEG, PNG or WebP images and see each one's type and size. Convert them to JPEG, PNG or WebP at high quality, balanced or small size. The picture is turned the way it is meant to be shown. Location and other photo details are removed, and transparent areas become white in JPEG. A few run at a time, and each file shows its own progress, result, Cancel and Show in folder. Files that cannot be converted are skipped, with the reason shown.
- **HEIC and AVIF photos.** Choose or drop HEIC, HEIF and AVIF photos, such as an iPhone's, see each one's type and size, and convert them to JPEG, PNG or WebP like other images. Tiled photos convert at full size, turned, mirrored and cropped as they are meant to be shown, Display P3 colours are kept, and 10-bit AVIF converts correctly. Transparency is kept in PNG and WebP. A file with several images converts its main one, an animated AVIF one frame, and a photo with an HDR gain map its standard picture; the result says what was left out. HDR photos, damaged files and images over 100 megapixels are refused, with the reason. Convertit reads them with its own helper, built on libheif, which runs on your computer. This has been tested in CI, but not yet tried by hand in the app.

- **Video.** Choose or drop MP4, MOV, MKV or WebM videos with H.264, HEVC, MPEG-4, VP8 or VP9 video, and convert them to MP4 with H.264 video, balanced or as a smaller file, at their own size or capped at 1080p, 720p or 480p. The picture is never enlarged, turned videos are stood upright, and a variable frame rate stays variable. Every audio track is kept: AAC, AC-3, E-AC-3 and MP3 at 16 kHz or more are copied, and other audio becomes AAC. Subtitles, cover pictures, other video tracks, data and attachments are left out, and the result lists them. Each result is checked before it is saved, and one larger than its original says so. Convertit uses Windows' own H.264 encoder; Windows N editions need Microsoft's Media Feature Pack, and Convertit says so if it is missing. This has been tested in CI, but not yet tried by hand in the app.
- **Subtitles.** Choose or drop a video, and Convert lists its subtitle tracks below the conversion choices, with each one's language and format and which are forced or default. Save a text track (SRT, ASS, SSA as ASS, WebVTT, or MP4's own text, which becomes SRT without its styling) as a file next to the video, named so players find it, such as `film.ar.srt`. The saved file is checked to be UTF-8 and to hold as many cues as the track, at the same times; a track saved as it is is also checked to hold the same text. Or burn a track, or an `.srt`, `.ass` or `.ssa` file, into an MP4 copy, converted like a video with every audio track kept. Arabic and other right-to-left text is shaped, its letters joined, with Windows' own fonts. Subtitle files in UTF-8, UTF-16 or a Windows code page such as Windows-1256 can be read; when a file is not Unicode, you choose its code page. Picture tracks (Blu-ray, DVD and DVB) can be burned in but not saved as text. Each result is checked before it is saved. This has been tested in CI, but not yet tried by hand in the app.

Audio, video and images all run in the same list. A mixed selection converts the files that match the chosen format and skips the others, with the reason shown.
- **Merge.** Choose or drop MP4, M4A or WAV files, set their order, and join them into one file without re-encoding. MP4 and M4A files can be joined with each other; WAV files only with other WAV files. The new file is saved next to the first, named after it with " joined" added, such as `talk joined.m4a`, or `talk joined (1).m4a` if that name is taken. Before anything is written, Convertit checks that the files can be joined: their audio and video tracks must be in the same order, with the same supported formats and settings. If they can't, it says which file differs and how. Only audio and video are kept; subtitles and cover pictures are left out. A merge shows its progress, can be cancelled and offers Show in folder.
- **PDFs.** Choose or drop PDFs and see each one's page count. In Merge, set their order and join them into one PDF next to the first, named like `report joined.pdf`. For each PDF, leave Pages blank for every page, or type pages and ranges such as 1-3, 5, or 9-7 for backwards. The page shows how many pages the merged PDF will have. A file with minor damage is repaired as it is read, and the page says so. Password-protected files, files too damaged to read and files that are not PDFs are refused by name before anything is written. PDFs cannot be merged with audio or video. The result is checked to have exactly the expected pages before it is saved, and a merge can be cancelled. Convert does not take PDFs.
- **Photos to PDF.** Choose or drop photos in Merge (JPEG, PNG, WebP, HEIC or AVIF), set their order and pick a size limit from 500 KB to 25 MB. Convertit makes one PDF, a page for each photo, that is never larger than the limit, saved next to the first photo and named like `scan joined.pdf`. One photo is enough. Each page is scaled down and compressed as far as the limit needs, so with many photos and a small limit, small print can become hard to read. To help, pages with more print and stamps get more of the limit, and where the detail is in a few places Convertit draws those parts sharper over the page. It finds them by a rule of thumb, which cannot tell a page number from decoration, so use Mark areas on a photo to choose what must stay readable: turn the page if it lies on its side, and add up to 12 areas over page numbers, stamps or anything else, by mouse or keyboard. Marked areas get bytes first. If they cannot fit within the limit, Convertit names the photo and keeps nothing. If the photos cannot fit, it says so and keeps nothing. The result says what the photos take and what the PDF takes. Photos cannot be mixed with other files. This has been tested in CI, but not yet tried by hand in the app.
- **Split a PDF.** Choose or drop a PDF in Split and type pages and ranges, such as 1-3, 5 or 8- for page 8 to the end, or choose Every page. Each range is saved as a new PDF next to the original, named after its pages, such as `report pages 1-3.pdf` or `report page 5.pdf`. Ranges may overlap, and a repeated range gets its own file, such as `report page 5 (1).pdf`. A split makes at most 1,000 PDFs, so Every page works for PDFs of up to 1,000 pages. The ranges run a few at a time, each with progress, Cancel and Show in folder. Each new PDF is checked to have exactly its pages before it is saved.
- **PDF pages.** Choose or drop a PDF in Pages to rotate, delete or extract pages. Rotate turns the pages you type, or every page, a quarter turn either way or half a turn. Delete leaves the pages you type out of the new PDF, which must keep at least one page. Extract copies the pages you type into a new PDF in the order typed, and a page can be typed more than once. Pages are typed as in Merge, such as 1-3, 5 or 9-7, and the page shows how many pages the new PDF will have before anything is written. Pages are copied as they are, not re-rendered. The new PDF is saved next to the original, such as `report rotated.pdf`, `report pages deleted.pdf` or `report pages extracted.pdf`, and is checked to have exactly the expected pages before it is saved. A change shows its progress, can be cancelled and offers Show in folder.
- **PDF passwords.** Choose or drop a PDF in Passwords to add a password or remove one you know.
  - **Add a password** asks for it twice, in fields that hide it unless you tick Show, and lets you choose whether someone with the password may print, copy text and pictures, or change pages, comments and forms. The new PDF, such as `report protected.pdf`, needs the password to open and is encrypted with AES-256. A PDF that already has a password is refused.
  - **Remove the password** takes the password the PDF opens with. For a PDF that opens without one but limits printing, copying or changes, it takes the owner password. The new PDF, such as `report unlocked.pdf`, opens without a password and with nothing restricted. A wrong password writes nothing.

  A password can be up to 127 bytes: 127 English letters, or about 60 Arabic ones. Convertit never keeps a password: qpdf receives it without it appearing in its command line, and it is left out of Recent conversions and every message, so Retry asks you to type it again. Each new PDF is checked to have the same pages and to pass qpdf's check before it is saved, and never replaces an existing file. A job shows its progress, can be cancelled and offers Show in folder.
- **Compress.** Choose or drop PDFs in Compress to make them smaller without changing what their pages show: images and fonts are kept as they are, and the file around them is packed tighter. A smaller copy is saved next to each PDF, such as `report optimized.pdf`, and each file shows its size before and after. Signed, encrypted and damaged PDFs, and any that would not get smaller, are left as they are, with the reason. Each copy is checked to have the same pages before it is saved. The PDFs run a few at a time, each with Cancel and Show in folder.
- **Split.** Choose or drop an MP4, M4A or WAV file and type up to 20 parts by their start and end, such as 1:05 to 2:10.5. Each part is saved as a new file next to the original, named after its times, such as `talk 1m05s-2m10.5s.mp4`. Two kinds of cut:
  - **Fast** copies the audio and video without re-encoding, so it is quick and keeps the quality. A part can start earlier than asked, because a copy can only start at certain frames (keyframes), and video can end a few frames later. Each part says where it really starts and ends.
  - **Accurate** starts and ends where asked and keeps only the audio, as MP3, a smaller MP3 or M4A at 128 kbit/s. It also takes MOV, MKV and WebM files.

  Each part shows its progress, can be cancelled and offers Show in folder. Its result is checked before it is saved.
- **Recent conversions.** Convert keeps a list of past conversions, merges, cuts, PDF splits, PDF page changes, PDF passwords added or removed, compressed PDFs and photos with metadata removed, even after a crash, with Retry for one that failed, was cancelled or was interrupted, if its originals are unchanged.
- **Metadata.** Choose or drop JPEG, PNG or WebP photos and see what each one says about where and when it was taken: its location, the date taken and other personal data. Remove the location only, or all personal data: EXIF, XMP, IPTC and comments, keeping only the picture, its colours and its orientation. The picture and its format are not changed. A new file is saved next to each photo, such as `photo no location.jpg` or `photo no personal data.jpg`, and never replaces an existing file. A photo with nothing to remove is skipped, with the reason. The photos run as a queue, with Cancel for each, Cancel all and Show in folder.
- **Rename.** Preview every new name, then rename the files and undo the last rename if you change your mind. Undo leaves alone any file edited or moved since.
- **Checksums.** Choose files to calculate their SHA-256, with progress and Stop. Compare each file with a pasted checksum; case and spaces around it are ignored. Or open a checksum file, in the forms `sha256sum` and many download pages use, to check every file it lists. Save the checksums as a checksum list, which never replaces an existing file. Files are only read. Links are not followed, and OneDrive files that are only online are skipped, not downloaded.
- **Tags.** Choose MP3, M4A, FLAC, OGG or OPUS files to see and edit their title, artist, album, album artist, track, year and genre. Edit one file, or tick several to set a field in all of them while their other fields stay as each file has them. Empty a field to remove it. Set a JPEG or PNG cover, or remove the cover, and see the current and the new cover as small previews. A tagged copy is saved next to each file, such as `song tagged.mp3`, and never replaces an existing file; the originals are not changed. A save can be stopped.
- **Duplicates.** Choose folders to find files with the same content, compared by size and then by SHA-256. A file with several hard links counts once. Links, system folders and OneDrive files that are only online are skipped, and the page says how many. Keep the newest copy, the oldest or the one with the shortest path, or tick copies by hand. Then confirm to move the ticked copies to the Recycle Bin, where they can be restored. Each file always keeps one copy where it is. Just before a copy moves, it and a kept copy are checked again by SHA-256, and afterwards each copy says where it is. If another file takes a copy's place at the last moment and goes to the Recycle Bin instead, Convertit puts it back if it can, and otherwise says it needs restoring from there. When Windows doesn't say where in the Recycle Bin a copy went, the page says it could not be checked there; it can be restored from there too. Nothing is deleted permanently: on a drive with no Recycle Bin, the copies stay where they are.
- **Archives.** Add files and folders and pack them into one zip next to the first, named after it, such as `Photos.zip`. Folders are packed with everything inside them, empty folders included, and links are left out. The zip is checked to hold exactly what was planned before it gets its name. Or choose a Zip or 7z archive to unpack it into a new folder next to it, named after it. Every name in the archive is checked before anything is written: an archive with unsafe names, names Windows would treat as the same, or far more data than it holds is refused, and links in it are never created. Password-protected archives cannot be unpacked yet. Both show progress, can be cancelled and offer Show in folder. A cancelled or failed one keeps nothing, and says so if a temporary file or folder could not be removed.
- **Language.** Choose English or العربية (Arabic) in the Language box at the top of the window. The change applies at once and is remembered. Until you choose, Convertit uses Windows' language if it has it, else English. In Arabic the window is laid out right to left. The Arabic text is a first draft that a native speaker has not yet reviewed. Some messages, such as why a file could not be read, are still in English.

Compress takes only PDFs so far. To save space with audio or images, use the smaller MP3 or the 128 kbit/s M4A for audio, or the small-size quality for images, in Convert.

| Feature | Status |
|---|---|
| Desktop app with navigation between Convert, Compress, Merge, Split, Pages, Passwords, Metadata, Rename, Checksums, Tags, Duplicates and Archives sections | ✅ Available |
| Choose MP4, MOV, MKV, WebM, M4A and WAV files and JPEG, PNG and WebP images in Convert (up to 1,000 at once) | ✅ Available |
| Drag and drop files into Convert, Compress, Merge, Split, Pages, Passwords and Metadata | ✅ Available |
| Open files with Convertit from File Explorer's right-click menu | 🚧 In progress |
| See details of each chosen MP4, MOV, MKV, WebM, M4A or WAV file (length, audio and video tracks) | ✅ Available |
| Save the audio of MP4, MOV, MKV, WebM, M4A and WAV files as MP3, M4A, WAV or FLAC | ✅ Available |
| Keep original: copy the audio as it is, or convert it with a note when it can't be kept | ✅ Available |
| Convert many files at once, a few at a time, with a result for each | ✅ Available |
| Progress, Cancel and Show in folder for each file, and Cancel all | ✅ Available |
| A smaller MP3 and a fixed 128 kbit/s M4A, with a note when a result is larger than its original | ✅ Available |
| List of recent conversions with Retry, kept after a crash | ✅ Available |
| Unfinished files Convertit made before a crash are removed at the next start it can remove them | ✅ Available |
| Converted files never replace existing ones | ✅ Available |
| Preview a bulk rename and spot name clashes before anything changes | ✅ Available |
| Apply a bulk rename and undo it | ✅ Available |
| Calculate SHA-256 checksums and compare them with an expected one | ✅ Available |
| Check files against a checksum file, and save checksums as one | ✅ Available |
| Find duplicate files and move the extra copies to the Recycle Bin | ✅ Available |
| Edit the tags and cover of music files, one or many at once, saved as tagged copies | ✅ Available |
| Remove the location, or all personal data, from JPEG, PNG and WebP photos | ✅ Available |
| Pack files and folders into a zip | ✅ Available |
| Unpack Zip and 7z archives into a new folder, refusing unsafe archives | ✅ Available |
| Convert and compress JPEG, PNG and WebP images | ✅ Available |
| Convert HEIC and AVIF photos, such as an iPhone's, to JPEG, PNG or WebP | 🚧 In progress |
| See the page count of each chosen PDF | ✅ Available |
| Merge PDFs in the order you choose | ✅ Available |
| Choose the pages of each PDF to merge | ✅ Available |
| Make photos into one PDF no larger than a size limit you pick | 🚧 In progress |
| Keep detailed parts of a photo's page sharper, found automatically or marked by hand, and turn pages | 🚧 In progress |
| Split a PDF into new PDFs by page ranges, or one per page | ✅ Available |
| Rotate, delete or extract pages of a PDF | ✅ Available |
| Add a password to a PDF, or remove one you know | ✅ Available |
| Make PDFs smaller without changing what their pages show | ✅ Available |
| Convert MP4, MOV, MKV and WebM videos to MP4, balanced or smaller, with an optional size cap | 🚧 In progress |
| Save subtitles from videos, or burn them into the picture | 🚧 In progress |
| Merge compatible MP4 and M4A files, or WAV files, in the order you choose, without re-encoding | ✅ Available |
| Split audio and video by time, with fast and accurate cuts | ✅ Available |
| English and Arabic, with the window laid out right to left in Arabic | ✅ Available |
| Saved presets and watched folders | 📋 Planned |
| Windows installer | 🚧 In progress |
| Portable copy: unzip it and run it, with its data kept beside it | 🚧 In progress |
| macOS and Linux | 📋 Planned |

## What's next

1. **Presets.** You will be able to save the settings you use and run them again.
2. **First release.** A signed Windows installer, checked on a clean PC with no network, as the first release you can download.

## Changelog

### 0.1.0 (in development, not released)

- The desktop app opens with navigation between its sections: Convert, Compress, Merge, Split, Pages, Passwords, Metadata, Rename, Checksums, Tags, Duplicates and Archives.
- Convert lets you choose MP4, M4A and WAV files with the Windows file dialog, or drop them onto the window.
- Rename previews bulk renames: find and replace, prefix, suffix, numbering and case rules, with every new name shown and clashes, invalid names and swaps flagged before anything changes.
- Convert shows the length and the audio and video tracks of each chosen MP4, M4A or WAV file.
- Convert turns the audio in an MP4, M4A or WAV file into MP3, or copies AAC audio into M4A without re-encoding. It shows progress, can cancel, checks the result, and offers Show in folder. The original is never changed, and the new file never replaces an existing one.
- Rename applies a previewed batch and can undo the last one. If any file changed since the preview, nothing is renamed. Undo skips files that were edited or moved since the rename and says why. If Convertit closes in the middle of a rename or undo, it puts back every file it can the next time it starts, and says if any could not be.
- Convert runs many files as one batch, a few at a time (you can choose how many), with progress, a result, Cancel and Show in folder for each file, Cancel all, and a summary. A file that fails does not stop the others, and files that cannot be converted are listed with the reason before anything runs.
- Convert adds two formats for saving space: a smaller MP3, and M4A at a fixed 128 kbit/s. Neither is always smaller than the original, so a result that ends up larger says so.
- Convert records each conversion. Recent conversions lists them with Retry, which first checks that the original is unchanged, and Clear finished. If Convertit closes before a conversion finishes, the next start marks it as interrupted, along with any that were still waiting. It also removes the unfinished file a conversion left, if that is still the file Convertit made; one it cannot remove yet is tried again at the next start. FFmpeg stops when Convertit does.
- Convert handles JPEG, PNG and WebP images: choose or drop them, see each one's type and size, and convert them to JPEG, PNG or WebP at high quality, balanced or small size, in the same list, history and Retry as audio. The picture is turned the way it is meant to be shown, and location and other photo details are removed. A colour profile is kept when it still describes the converted picture. Animated WebP and other image types are refused with a reason. Each result is checked before it is saved, and it never replaces an existing file.
- Merge joins MP4 and M4A files, or WAV files, in the order you choose, into one file next to the first, without re-encoding. It first checks that the files' audio and video tracks are in the same order, with the same supported formats and settings, and if not, it says which file differs and how. A merge shows progress and can be cancelled. Its result is checked before it is saved and never replaces an existing file. Merges are listed in Recent conversions with Retry, which first checks that none of the files changed.
- Split cuts up to 20 parts out of an MP4, M4A or WAV file, each saved next to it and named after its times. A fast cut copies the audio and video, and each part says where it really starts and ends. An accurate cut starts and ends where asked and re-encodes the audio. Parts run a few at a time, each with progress, Cancel and Show in folder. Each result is checked before it is saved and never replaces an existing file. Cuts are listed in Recent conversions with Retry, which first checks that the file is unchanged.
- PDFs can be chosen or dropped in Convert, Compress, Merge and Split, and each one shows its page count. Convert says it does not take PDFs. Merge joins PDFs in the order you choose into one PDF next to the first, without changing them. A file with minor damage is repaired as it is read. Password-protected files, files too damaged to read and files that are not PDFs are refused by name before anything is written. The merged file is checked to have exactly the expected pages before it is saved. It never replaces an existing file, and a merge can be cancelled. PDF merges are listed in Recent conversions with Retry. PDFs are read and merged with qpdf, which runs on your computer.
- Merge takes the pages to use from each PDF: every page, or pages and ranges such as 1-3, 5, or 9-7 for backwards.
- Split splits a PDF into new PDFs by page ranges, or one per page, next to the original and named after their pages. Each is checked to have exactly its pages and never replaces an existing file. PDF splits are listed in Recent conversions with Retry.
- Compress makes PDFs smaller without changing what their pages show, and shows each file's size before and after. Only a smaller copy is kept. Signed, encrypted and damaged PDFs, and any that would not get smaller, are left as they are, with the reason.
- Pages rotates, deletes or extracts the pages you type from a PDF into a new PDF next to it, copying the pages as they are. Each new PDF is checked to have exactly the expected pages and never replaces an existing file. Page changes are listed in Recent conversions with Retry.
- Passwords adds a password to a PDF, encrypted with AES-256, with a choice of whether printing, copying and changes are allowed, or removes a password you know, using the owner password for a PDF that only limits what can be done with it. The new PDF is saved next to the original and checked before it is saved. A wrong password writes nothing. The password is typed twice for a new PDF, in fields that hide it, and Convertit never keeps it: it is passed to qpdf without appearing in its command line and is left out of Recent conversions and every message.
- Checksums calculates the SHA-256 of chosen files, with progress and Stop, and compares each with a pasted checksum. It also checks files against a checksum file and saves checksums as a checksum list, which never replaces an existing file. Files are only read; links are not followed, and OneDrive files that are only online are skipped, not downloaded.
- Duplicates finds files with the same content in chosen folders, by size and then SHA-256, counting a file with several hard links once. Keep the newest, the oldest or the shortest path, or tick copies by hand, then confirm to move the others to the Recycle Bin. Each file always keeps one copy, each copy and a kept one are checked again just before the move, each copy then says where it is, and nothing is deleted permanently.
- Every change to `main` is built and checked on Windows automatically.
- A per-user Windows installer is built and test-installed for every pull request and every push to `main`. It includes the PDF engine, Convertit's licence and the notices of everything it ships.
- Convertit builds its own small FFmpeg from source, with only what it uses and no network code, and publishes it with its source. The installer puts it in the `engine` folder, where Convertit looks for it, and its check makes an MP3 with the installed copy. The audio and video tests run against it in CI.
- Convert adds WAV and FLAC. Keep original replaces the M4A copy of AAC audio: it copies AAC, ALAC, MP3, FLAC and WAV-style PCM audio as it is into a file of its own type, and converts anything else, saying so.
- Files opened with Convertit go to the window already open, which comes to the front, and are checked like a drop. The installer registers **Convert with Convertit** in File Explorer's right-click menu for MP4, MOV, MKV, WebM, M4A, WAV, JPEG, PNG, WebP and PDF files, and uninstalling removes it. On Windows 11 it should appear under **Show more options**. CI checks the registry entries, but the menu has not yet been tried in File Explorer by hand.
- A portable copy runs from a folder on a local drive, such as a USB stick, without being installed. From a network share it cannot run its engines, because Convertit runs engines only from local drives. With `portable.txt` beside `convertit.exe`, Convertit keeps its data, including WebView2's, in a `data` folder beside it. If that folder cannot be written, it says why. If Microsoft's WebView2 Runtime is missing, Convertit says where to get it.
- Tags edits the title, artist, album, album artist, track, year, genre and cover of MP3, M4A, FLAC, OGG and OPUS files, one or many at once, and saves a tagged copy next to each file. The originals are not changed, and a copy never replaces an existing file. If Convertit closes while a copy is being saved, its unfinished file is removed at the next start that can remove it. The current cover and a newly chosen one are shown as small previews.
- The window can be shown in Arabic as well as English. Choose from the Language box at the top: the change applies at once and is remembered, and the window is laid out right to left in Arabic. Until you choose, Convertit follows Windows' language. The Arabic text is a first draft, and some messages, such as why a file could not be read, are still in English.
- Metadata removes the location, or all personal data, from JPEG, PNG and WebP photos without changing the picture or its format. It shows what each photo holds first, saves a new file next to each one and never replaces an existing file. Removals are listed in Recent conversions with Retry.
- Archives packs chosen files and folders into a zip next to the first, and unpacks a Zip or 7z archive into a new folder next to it. Every entry is checked before anything is written, unsafe archives are refused, links are never created, and nothing is kept when an unpacking is cancelled or fails, unless its temporary folder cannot be removed, which the page then says.
- Convert, its file dialog and the File Explorer menu take MOV, MKV and WebM files as well. Merge and a fast cut in Split, which keep a file's type, say before anything runs that they cannot write these.
- Convert turns MP4, MOV, MKV and WebM videos into MP4 with H.264 video, balanced or smaller, with an optional 1080p, 720p or 480p cap. It never enlarges the picture, keeps every audio track (copying AAC, AC-3, E-AC-3 and MP3 at 16 kHz or more, and encoding the rest to AAC), lists the tracks it leaves out, checks each result before saving it, and flags a result larger than its original. It uses Windows' own H.264 encoder, so Convertit's FFmpeg stays LGPL. It has not yet been tried by hand in the app.
- Convert, its file dialog and the File Explorer menu take HEIC, HEIF and AVIF photos, and convert them to JPEG, PNG or WebP with Convertit's own helper, built on libheif. Tiled iPhone photos convert at full size, turned, mirrored and cropped as they are meant to be shown. Display P3 colours are kept, 10-bit AVIF converts correctly, and transparency is kept in PNG and WebP. A file's main image is converted, and the result says what was left out: other images, an HDR gain map, or the rest of an animation. HDR, damaged and oversized files are refused with the reason. The installer and portable copy include the helper.
- Convert lists each video's subtitle tracks, saves a text track as a file next to the video, and burns a track or an SRT, ASS or SSA file into an MP4 copy, with Arabic and other right-to-left text shaped. Subtitle files in UTF-8, UTF-16 or a Windows code page are read. Picture tracks can be burned in but not saved as text. It has not yet been tried by hand in the app.
- Merge makes photos into one PDF, a page each, no larger than a size limit you pick, and says what the photos and the PDF take. It keeps nothing if the photos cannot fit. These jobs are listed in Recent conversions with Retry.
- A PDF made from photos gives pages with more detail more of the size limit and draws detailed parts sharper over the page. Mark areas turns a photo's page and marks the parts to keep sharp; a retried job keeps its marks.

## Download

There is no release yet. Each CI run builds an unsigned test installer, kept for 14 days as the run's `convertit-installer-<commit>` artifact on the [Windows build](https://github.com/TheAnalystAbdalrahman/Convertit/actions/workflows/windows.yml) page (you need to be signed in to GitHub to download it). It is about 19 MB, installs for your Windows account only, with no administrator rights, and includes Convertit's FFmpeg, qpdf and HEIC and AVIF helper, the engines that the audio, video, PDF and HEIC and AVIF features use. Windows may warn that it is from an unknown publisher, because it is not signed. It registers **Convert with Convertit** in File Explorer's right-click menu for the files Convertit opens. The menu has not yet been tried in File Explorer by hand.

Each run also builds a portable copy, kept as the `convertit-portable-<commit>` artifact, about 24 MB. Unzip it to a folder on a local drive, such as a USB stick, and run `Convertit\convertit.exe`; from a network share it cannot run its engines. It needs no installation and keeps its data in a `data` folder beside it. It needs Microsoft's WebView2 Runtime, which Windows 11 includes; if the runtime is missing, Convertit says where to get it. The portable copy does not add the File Explorer entry. It has not yet been tried by hand from a USB stick or on another PC.

To build it yourself, follow [Windows development](#windows-development) below. [docs/architecture/windows-installer.md](docs/architecture/windows-installer.md) explains how the installer is built and checked.

## Windows development

Install Node.js from `.node-version`, Rust via `rustup`, the Microsoft C++ build tools with the Windows SDK, and the WebView2 Runtime. Use Rust's Windows MSVC host. See the [Tauri prerequisites](https://v2.tauri.app/start/prerequisites/#windows).

If you extracted the portable Node.js archive to `.tools/node-v24.23.0-win-x64`, put it and Rust on this PowerShell session's PATH from the repository root.

```powershell
$nodeDir = Join-Path $PWD '.tools/node-v24.23.0-win-x64'
$cargoBin = Join-Path $env:USERPROFILE '.cargo/bin'
$env:Path = "$nodeDir;$cargoBin;$env:Path"
```

```powershell
npm ci
npm run tauri -- dev
```

Select **Check connection** in the desktop window. The status should report the app name and version returned by Rust.

- **Convert**, **Merge** and **Split** use FFmpeg. To get Convertit's FFmpeg engine, follow [fixtures/FFMPEG.md](fixtures/FFMPEG.md), then set `CONVERTIT_ENGINE_DIR` to the prepared folder before starting the app. Without it, Convert cannot read or convert audio and video files, Merge cannot merge, and Split cannot cut. Images do not need it.
- **HEIC and AVIF** photos are read by Convertit's helper. To get it, follow [fixtures/HEIF.md](fixtures/HEIF.md), then set `CONVERTIT_HEIF_ENGINE_DIR` to the prepared `heif-engine` folder before starting the app. Without it, HEIC and AVIF photos still show their type and size, but cannot be converted.
- **PDFs** use qpdf. To get the development engine, follow [fixtures/QPDF.md](fixtures/QPDF.md), then set `CONVERTIT_PDF_ENGINE_DIR` to the prepared folder before starting the app. Without it, chosen PDFs show that the PDF engine is missing, and Merge, Split, Compress, Pages and Passwords cannot work on PDFs.
- **Rename** renames real files. Try it on copies first.

To type-check and bundle the frontend, run `npm run build`. To run the frontend unit and component tests, run `npm test`. To compile the desktop executable with embedded frontend assets, run `npm run tauri -- build --no-bundle`. The executable is `src-tauri/target/release/convertit.exe`.

## Continuous integration

`.github/workflows/windows.yml` runs on pull requests targeting `main` and on pushes to `main`. It uses a `windows-2025` runner, Node.js from `.node-version`, and the Rust toolchain pinned in `rust-toolchain.toml`. It checks formatting, the Cargo lockfile and the licences of third-party code, runs the frontend tests, compiles the release executable without bundling, runs Clippy and runs the Rust tests. Before the Rust tests, it downloads the qpdf, FFmpeg and HEIC and AVIF helper releases pinned in `scripts/dev-pdf-engine-lock.json`, `scripts/dev-media-engine-lock.json` and `scripts/dev-heif-engine-lock.json`, checks their sizes and SHA-256s, runs the helper on every HEIC and AVIF test file, and makes the MP4 test files, so the PDF, audio, video and HEIC and AVIF tests run the real engines. It then builds the Windows installer, installs it silently, checks the installed files, runs the installed qpdf, makes an MP3 with the installed FFmpeg and reads a HEIC with the installed helper, uninstalls it, and uploads the installer with its SHA-256 as an artifact. It checks that installing adds the File Explorer entries and uninstalling removes them. It then builds the portable zip and unpacks it to a folder whose name has a space and non-Latin characters. It checks the copy like an installation and runs it. It confirms that Convertit kept its data beside it, added nothing at the top of `%APPDATA%` or `%LOCALAPPDATA%` (apart from a `Temp` folder in either, which it does not check), and wrote nothing that names Convertit under `HKEY_CURRENT_USER\Software`, then uploads the zip.

`.github/workflows/ffmpeg-engine.yml` builds Convertit's FFmpeg from source when its recipe changes, and tests it on Windows. Run by hand on `main`, it publishes the build as an `engine-ffmpeg-<version>-<n>` prerelease with its source; see [docs/architecture/ffmpeg-packaging.md](docs/architecture/ffmpeg-packaging.md). `.github/workflows/heif-engine.yml` does the same for the HEIC and AVIF helper, published as `engine-heif-<version>-<n>`; see [docs/architecture/heif-avif-decoding.md](docs/architecture/heif-avif-decoding.md).

To reproduce the checks locally, run these from the repository root in the same order:

```powershell
cargo fmt --manifest-path src-tauri/Cargo.toml --all --check
cargo fetch --manifest-path src-tauri/Cargo.toml --locked --target x86_64-pc-windows-msvc
python -m unittest discover -s scripts -p 'test_licence_inventory.py'
python scripts/licence_inventory.py --check
npm ci
npm test
npm run tauri -- build --no-bundle -- --locked
cargo clippy --manifest-path src-tauri/Cargo.toml --locked --all-targets -- -D warnings
cargo test --manifest-path src-tauri/Cargo.toml --locked
```

The release build runs `npm run build` itself, so you don't need a separate frontend build. The Rust tests that need FFmpeg, qpdf or the HEIC and AVIF helper skip themselves unless `CONVERTIT_ENGINE_DIR`, `CONVERTIT_PDF_ENGINE_DIR` or `CONVERTIT_HEIF_ENGINE_DIR` is set, as described in [Windows development](#windows-development). If the formatting check fails, run `cargo fmt --manifest-path src-tauri/Cargo.toml --all` and commit the result.

## Licence

Convertit is released under the [MIT licence](LICENSE). The libraries it uses and the engines it runs, such as FFmpeg, keep their own licences. Convertit's FFmpeg is an LGPL build, and its complete source is published with each engine release. See [docs/licensing.md](docs/licensing.md) for what ships and what each release must include. The installer adds `LICENSE.txt` and `THIRD-PARTY-NOTICES.txt` to the install folder.
