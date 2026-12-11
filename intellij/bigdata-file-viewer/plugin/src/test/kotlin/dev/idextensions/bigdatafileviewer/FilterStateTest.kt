package dev.idextensions.bigdatafileviewer

import junit.framework.TestCase

class FilterStateTest : TestCase() {
    private val contains = ColumnFilter("", FilterOp.CONTAINS, "a", ignoreCase = true)
    private val isNull = ColumnFilter("", FilterOp.IS_NULL)

    fun `test empty state is inactive`() {
        assertFalse(FilterState().active)
        assertEquals(emptyList<ColumnFilter>(), FilterState().toWire(listOf("a")))
    }

    fun `test with adds replaces and removes a column filter`() {
        val one = FilterState().with(1, contains)
        assertTrue(one.active)
        assertEquals(contains, one.filters[1])
        val replaced = one.with(1, isNull)
        assertEquals(isNull, replaced.filters[1])
        assertEquals(1, replaced.filters.size)
        assertFalse(replaced.with(1, null).active)
        assertEquals(one, one.with(5, null)) // removing an absent column changes nothing
    }

    fun `test with does not modify the receiver`() {
        val a = FilterState()
        a.with(0, contains)
        assertFalse(a.active)
    }

    fun `test to_wire names the columns in column order`() {
        val s = FilterState().with(2, isNull).with(0, contains)
        assertEquals(
            listOf(contains.copy(column = "id"), isNull.copy(column = "score")),
            s.toWire(listOf("id", "name", "score")),
        )
    }
}
