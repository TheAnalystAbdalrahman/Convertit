import tempfile
import unittest
from pathlib import Path

import ffmpeg_notices

LGPL = "/*\n * This file is part of FFmpeg.\n * under the terms of the GNU Lesser General Public License\n */\n"
GPL = "/*\n * under the terms of the GNU General Public License as published by\n */\n"
IJG = "/*\n * This file is part of the Independent JPEG Group's software.\n *\n * Permission is hereby granted.\n */\n"
ISC = ";*****\n;* x86inc.asm\n;*\n;* Permission to use, copy, modify\n;*****\n\n%define x 1\n"


class NoticesTest(unittest.TestCase):
    def build(self, files, objects):
        """A build tree: source files, and objects with their dependency files (None: no .d)."""
        root = Path(tempfile.mkdtemp())
        for name, text in {**files, **{obj: "" for obj in objects}}.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(text, encoding="utf-8")
        for obj, deps in objects.items():
            if deps is not None:
                (root / obj).with_suffix(".d").write_text(deps, encoding="utf-8")
        return root

    def test_copies_other_terms_with_the_ijg_statement(self):
        root = self.build(
            {"lib/a.c": LGPL, "lib/jrevdct.c": IJG, "lib/j2.c": IJG, "lib/x86inc.asm": ISC, "lib/unused.c": IJG},
            {
                "lib/a.o": "lib/a.o: lib/a.c lib/jrevdct.c config.h /usr/include/stdio.h \\\n  lib/j2.c\n",
                "lib/b.o": "lib/b.o : .//lib/x86inc.asm\n",
                "ffbuild/tool.o": None,
                "res/page.css.o": None,
            },
        )
        (root / "res" / "page.css").write_text("/* Permission is granted to embed. */\n", encoding="utf-8")
        text = ffmpeg_notices.notices(root)
        self.assertIn("Files: res/page.css\n\nPermission is granted to embed.", text)
        self.assertIn(ffmpeg_notices.IJG_STATEMENT, text)
        self.assertIn(
            "Files: lib/j2.c, lib/jrevdct.c\n\nThis file is part of the Independent JPEG Group's software."
            "\n\nPermission is hereby granted.",
            text,
        )
        self.assertIn("Files: lib/x86inc.asm\n\nx86inc.asm\n\nPermission to use, copy, modify\n", text)
        self.assertNotIn("lib/a.c", text)
        self.assertNotIn("unused", text)

    def test_follows_assembly_includes_and_needs_no_ijg_statement_without_ijg_code(self):
        root = self.build(
            {
                "lib/x86/dsp.asm": LGPL.replace("/*", ";").replace(" */", ";").replace(" *", ";")
                + '%include "lib/x86/util.asm"\n%include "missing.asm"\n',
                "lib/x86/util.asm": '; LGPL, Lesser General Public License\n%INCLUDE "inc.asm"\n',
                "lib/x86/inc.asm": ISC,
            },
            {"lib/x86/dsp.o": "lib/x86/dsp.o : lib/x86/dsp.asm\n"},
        )
        text = ffmpeg_notices.notices(root)
        self.assertIn("Files: lib/x86/inc.asm\n", text)
        self.assertNotIn(ffmpeg_notices.IJG_STATEMENT, text)

    def test_names_the_programs_the_code_went_into(self):
        root = self.build({"lib/a.c": LGPL}, {"lib/a.o": "lib/a.o: lib/a.c\n"})
        # The FFmpeg engine's header, unchanged from the notices it shipped with.
        self.assertTrue(ffmpeg_notices.notices(root).startswith(
            "Notices for the parts of FFmpeg in Convertit's engine under terms other than the LGPL\n"
            "\n"
            "FFmpeg as a whole is licensed under the GNU Lesser General Public License version 2.1 or\n"
            "later (FFmpeg-COPYING.LGPLv2.1.txt). The files below were compiled into ffmpeg.exe and\n"
            "ffprobe.exe and carry their own terms, reproduced from their headers. This list was\n"
            "written by scripts/ffmpeg_notices.py from the build's dependency files.\n"
        ))
        text = ffmpeg_notices.notices(root, ("convertit-heif.exe",))
        self.assertIn("compiled into convertit-heif.exe and carry", " ".join(text.split()))
        self.assertNotIn("ffprobe", text)

    def test_refuses_gpl_code(self):
        root = self.build({"lib/a.c": LGPL, "lib/eq.c": GPL}, {"lib/a.o": "lib/a.o: lib/a.c lib/eq.c\n"})
        with self.assertRaisesRegex(ffmpeg_notices.NoticeError, "lib/eq.c is under the GPL"):
            ffmpeg_notices.notices(root)

    def test_refuses_an_object_without_its_dependency_file(self):
        root = self.build({"lib/a.c": LGPL}, {"lib/a.o": "lib/a.o: lib/a.c\n", "lib/x86/b.o": None})
        with self.assertRaisesRegex(ffmpeg_notices.NoticeError, "1 objects have no dependency file, such as lib/x86/b.o"):
            ffmpeg_notices.notices(root)

    def test_refuses_a_tree_without_objects(self):
        with self.assertRaisesRegex(ffmpeg_notices.NoticeError, "no objects"):
            ffmpeg_notices.notices(Path(tempfile.mkdtemp()))


if __name__ == "__main__":
    unittest.main()
