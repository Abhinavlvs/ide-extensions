package dev.idextensions.bigdatafileviewer

import junit.framework.TestCase

class SortStateTest : TestCase() {
    fun `test sort_cycles_asc_desc_off`() {
        val a = SortState().click(2)
        assertEquals(SortState(2, false), a)
        val d = a.click(2)
        assertEquals(SortState(2, true), d)
        val off = d.click(2)
        assertEquals(SortState(), off)
        assertNull(off.column)
    }

    fun `test new_column_resets_to_asc`() {
        val s = SortState().click(1).click(1) // column 1 descending
        assertEquals(SortState(3, false), s.click(3))
    }
}
