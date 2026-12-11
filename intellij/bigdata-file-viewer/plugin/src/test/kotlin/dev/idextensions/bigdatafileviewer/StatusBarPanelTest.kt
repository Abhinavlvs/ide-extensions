package dev.idextensions.bigdatafileviewer

import junit.framework.TestCase

class StatusBarPanelTest : TestCase() {
    private fun info(rows: Long?, loaded: Long, capped: Boolean) =
        OpenInfo("parquet", listOf(ColumnInfo("a", "Int64")), rows, loaded, capped)

    fun `test rows_text_pluralizes_groups_and_never_waits_for_a_count`() {
        assertEquals("1 row", StatusBarPanel.rowsText(info(1, 1, false)))
        assertEquals("1,234 rows", StatusBarPanel.rowsText(info(1234, 1234, false)))
        assertEquals("2 rows loaded of 1,000,000", StatusBarPanel.rowsText(info(1_000_000, 2, true)))
        assertEquals("2,000,000+ rows loaded", StatusBarPanel.rowsText(info(null, 2_000_000, true)))
        assertEquals("5 rows loaded", StatusBarPanel.rowsText(info(null, 5, false)))
    }

    fun `test load all link is hidden once load all has run on a still capped file`() {
        val bar = StatusBarPanel("/f.parquet") {}
        val capped = info(10_000_000, 2_000_000, true)
        bar.update(capped)
        assertTrue(bar.loadAllLink.isVisible)
        bar.update(info(20_000_000, 10_000_000, true), loadAllDone = true)
        assertFalse(bar.loadAllLink.isVisible)
        bar.update(capped) // a fresh open shows it again
        assertTrue(bar.loadAllLink.isVisible)
    }

    fun `test rows_text_with_a_filter_shows_matches_of_loaded_rows`() {
        assertEquals("412 of 2,000,000 loaded rows match", StatusBarPanel.rowsText(info(null, 2_000_000, true), 412))
        assertEquals("0 of 5 loaded rows match", StatusBarPanel.rowsText(info(5, 5, false), 0))
        assertEquals("1 of 1,234 loaded rows match", StatusBarPanel.rowsText(info(1234, 1234, false), 1))
    }

    fun `test update_shows_the_filter_count_and_clearing_restores_the_plain_text`() {
        val bar = StatusBarPanel("/f.parquet") {}
        val i = info(2_000_000, 2_000_000, false)
        bar.update(i, matched = 412)
        assertTrue(bar.summary(), bar.summary().contains("412 of 2,000,000 loaded rows match"))
        bar.update(i)
        assertTrue(bar.summary(), bar.summary().contains("2,000,000 rows"))
        assertFalse(bar.summary().contains("match"))
    }

    fun `test the export link is always shown and runs the export action`() {
        val bar = StatusBarPanel("/f.parquet") {}
        var exports = 0
        bar.onExport = { exports++ }
        bar.update(info(5, 5, false))
        assertTrue(bar.exportLink.isVisible)
        assertTrue(bar.summary(), bar.summary().endsWith("Export..."))
        bar.exportLink.doClick()
        assertEquals(1, exports)
    }
}
