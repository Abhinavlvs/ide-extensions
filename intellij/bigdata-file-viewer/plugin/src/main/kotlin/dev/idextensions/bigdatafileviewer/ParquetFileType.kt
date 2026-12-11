package dev.idextensions.bigdatafileviewer

import com.intellij.icons.AllIcons
import com.intellij.openapi.fileTypes.FileType
import javax.swing.Icon

object ParquetFileType : FileType {
    override fun getName(): String = "Parquet"

    override fun getDescription(): String = "Parquet data file"

    override fun getDefaultExtension(): String = "parquet"

    override fun getIcon(): Icon = AllIcons.FileTypes.Any_type

    override fun isBinary(): Boolean = true

    override fun isReadOnly(): Boolean = true
}
