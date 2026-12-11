package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.fileEditor.FileEditor
import com.intellij.openapi.fileEditor.FileEditorPolicy
import com.intellij.openapi.fileEditor.FileEditorProvider
import com.intellij.openapi.project.DumbAware
import com.intellij.openapi.project.Project
import com.intellij.openapi.vfs.VirtualFile

class BigDataEditorProvider :
    FileEditorProvider,
    DumbAware {
    override fun accept(project: Project, file: VirtualFile): Boolean = file.extension?.lowercase() in SUPPORTED_EXTENSIONS

    override fun createEditor(project: Project, file: VirtualFile): FileEditor = BigDataEditor(project, file)

    override fun getEditorTypeId(): String = EDITOR_TYPE_ID

    override fun getPolicy(): FileEditorPolicy = FileEditorPolicy.HIDE_DEFAULT_EDITOR

    companion object {
        const val EDITOR_TYPE_ID = "bigdata-file-viewer"
        private val SUPPORTED_EXTENSIONS = setOf("avro", "parquet")
    }
}
