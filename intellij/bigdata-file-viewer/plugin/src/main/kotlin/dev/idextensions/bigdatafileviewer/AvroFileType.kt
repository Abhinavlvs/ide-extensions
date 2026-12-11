package dev.idextensions.bigdatafileviewer

import com.intellij.icons.AllIcons
import com.intellij.openapi.fileTypes.FileType
import javax.swing.Icon

object AvroFileType : FileType {
    override fun getName(): String = "Avro"

    override fun getDescription(): String = "Avro data file"

    override fun getDefaultExtension(): String = "avro"

    override fun getIcon(): Icon = AllIcons.FileTypes.Any_type

    override fun isBinary(): Boolean = true

    override fun isReadOnly(): Boolean = true
}
