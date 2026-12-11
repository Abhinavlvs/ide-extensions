package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.fileTypes.FileTypeManager
import com.intellij.testFramework.fixtures.BasePlatformTestCase

class FileTypeTest : BasePlatformTestCase() {
    fun `test provider_accepts_avro_and_parquet_only`() {
        val provider = BigDataEditorProvider()
        val avro = myFixture.tempDirFixture.createFile("a.avro")
        val parquet = myFixture.tempDirFixture.createFile("b.PARQUET")
        val txt = myFixture.tempDirFixture.createFile("c.txt")
        assertTrue(provider.accept(project, avro))
        assertTrue(provider.accept(project, parquet))
        assertFalse(provider.accept(project, txt))
    }

    fun `test file_types_register_by_extension`() {
        val mgr = FileTypeManager.getInstance()
        assertSame(AvroFileType, mgr.getFileTypeByFileName("x.avro"))
        assertSame(ParquetFileType, mgr.getFileTypeByFileName("x.parquet"))
        assertTrue(AvroFileType.isBinary)
        assertTrue(ParquetFileType.isBinary)
        assertNotSame(AvroFileType, mgr.getFileTypeByFileName("x.txt"))
    }
}
