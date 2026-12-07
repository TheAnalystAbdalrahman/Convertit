import tempfile
import unittest
from pathlib import Path

import ffmpeg_notices

LGPL = "/*\n * This file is part of FFmpeg.\n * under the terms of the GNU Lesser General Public License\n */\n"
GPL = "/*\n * under the terms of the GNU General Public License as published by\n */\n"
IJG = "/*\n * This file is part of the Independent JPEG Group's software.\n *\n * Permission is hereby granted.\n */\n"
ISC = ";*****\n;* x86inc.asm\n;*\n;* Permission to use, copy, modify\n;*****\n\n%define x 1\n"


class NoticesTest(unittest.TestCase):
    def build(self, files, deps):
        root = Path(tempfile.mkdtemp())
        for name, text in files.items():
            (root / name).parent.mkdir(parents=True, exist_ok=True)
            (root / name).write_text(text, encoding="utf-8")
        (root / "lib" / "all.d").write_text(deps, encoding="utf-8")
        return root

    def test_copies_other_terms_with_the_ijg_statement(self):
        root = self.build(
            {"lib/a.c": LGPL, "lib/jrevdct.c": IJG, "lib/j2.c": IJG, "lib/x86inc.asm": ISC, "lib/unused.c": IJG},
            "lib/a.o: lib/a.c lib/jrevdct.c config.h /usr/include/stdio.h \\\n  lib/j2.c\n"
            "lib/b.o: ./lib/x86inc.asm\n",
        )
        text = ffmpeg_notices.notices(root)
        self.assertIn(ffmpeg_notices.IJG_STATEMENT, text)
        self.assertIn("Files: lib/j2.c, lib/jrevdct.c\n\nThis file is part of the Independent JPEG Group's software.\n\nPermission is hereby granted.", text)
        self.assertIn("Files: lib/x86inc.asm\n\nx86inc.asm\n\nPermission to use, copy, modify\n", text)
        self.assertNotIn("lib/a.c", text)
        self.assertNotIn("unused", text)

    def test_no_ijg_statement_without_ijg_code(self):
        root = self.build({"lib/x86inc.asm": ISC}, "lib/b.o: lib/x86inc.asm\n")
        self.assertNotIn(ffmpeg_notices.IJG_STATEMENT, ffmpeg_notices.notices(root))

    def test_refuses_gpl_code(self):
        root = self.build({"lib/a.c": LGPL, "lib/eq.c": GPL}, "lib/a.o: lib/a.c lib/eq.c\n")
        with self.assertRaisesRegex(ffmpeg_notices.NoticeError, "lib/eq.c is under the GPL"):
            ffmpeg_notices.notices(root)

    def test_refuses_a_tree_without_dependency_files(self):
        with self.assertRaisesRegex(ffmpeg_notices.NoticeError, "no dependency files"):
            ffmpeg_notices.notices(Path(tempfile.mkdtemp()))


if __name__ == "__main__":
    unittest.main()
