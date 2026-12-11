package dev.idextensions.bigdatafileviewer

import com.intellij.openapi.util.text.StringUtil
import javax.swing.JComponent

// Text that comes from a data file (cell values, column names, paths, error messages) is untrusted. These helpers
// keep it from being interpreted (Swing renders any label text that starts with `<html>` as HTML, which fetches
// images from the network) or from spoofing what the user sees (bidi overrides, invisible characters).

/** Client property Swing's `BasicHTML` checks: when true the text is always drawn as plain text. */
private const val HTML_DISABLE = "html.disable"

/** Makes [this] draw its text literally. Call it before the first `setText`, a later call does not rebuild an existing view. */
internal fun <T : JComponent> T.plainText(): T = apply { putClientProperty(HTML_DISABLE, true) }

/**
 * True for code points that hide, reorder or fake text and so are shown as escapes:
 * - C0 and C1 controls (except tab), line and paragraph separators;
 * - every format character (`Character.FORMAT`): bidi marks, embeddings, overrides and isolates, zero-width space,
 *   word joiner, soft hyphen U+00AD, invisible operators U+2061..U+2064, deprecated U+206A..U+206F, interlinear
 *   annotation U+FFF9..U+FFFB, the BOM U+FEFF, the Arabic letter mark U+061C and the tag characters U+E0000..U+E007F;
 * - unpaired surrogates (see [visibleEscapes]).
 *
 * Exception: U+200C (ZWNJ) and U+200D (ZWJ) stay as they are, because emoji ZWJ sequences and Persian and Indic text
 * need them. They are invisible but neither hide nor reorder text.
 */
internal fun isSpoofingCodePoint(cp: Int): Boolean = when {
    cp == 0x09 || cp == 0x200C || cp == 0x200D -> false
    cp == 0x2028 || cp == 0x2029 -> true
    cp in 0xE0000..0xE007F -> true
    cp in 0x2061..0x2064 || cp in 0x206A..0x206F || cp in 0xFFF9..0xFFFB -> true
    else -> Character.getType(cp).let { it == Character.CONTROL.toInt() || it == Character.FORMAT.toInt() }
}

/** [isSpoofingCodePoint] for a single UTF-16 unit (a surrogate alone is never spoofing here, [visibleEscapes] pairs them). */
internal fun isSpoofingChar(c: Char): Boolean = !Character.isSurrogate(c) && isSpoofingCodePoint(c.code)

/**
 * Replaces every spoofing code point and every unpaired surrogate by a visible `{U+XXXX}` marker. With [keepNewlines]
 * a line feed stays (tooltips wrap on it). Valid surrogate pairs (emoji, CJK extensions) are kept whole.
 */
internal fun visibleEscapes(s: String, keepNewlines: Boolean = false): String {
    var i = 0
    var out: StringBuilder? = null
    while (i < s.length) {
        val cp = s.codePointAt(i)
        val len = Character.charCount(cp)
        val lone = cp in 0xD800..0xDFFF
        if ((lone || isSpoofingCodePoint(cp)) && !(keepNewlines && cp == '\n'.code)) {
            val sb = out ?: StringBuilder(s.length + 16).append(s, 0, i).also { out = it }
            sb.append("{U+").append("%04X".format(cp)).append('}')
        } else {
            out?.appendCodePoint(cp)
        }
        i += len
    }
    return out?.toString() ?: s
}

/** Longest text a cell renders or measures; the rest is cut with an ellipsis (the tooltip keeps up to [MAX_TOOLTIP_CHARS]). */
internal const val MAX_CELL_CHARS = 300
internal const val MAX_TOOLTIP_CHARS = 2000

/** The first [n] chars of [s], backing off one char when the cut would split a surrogate pair. */
internal fun cutAt(s: String, n: Int): String {
    if (s.length <= n) return s
    val end = if (n > 0 && s[n - 1].isHighSurrogate()) n - 1 else n
    return s.substring(0, end)
}

/** Cell and header text: cut first (so escapes cannot grow it far), then control characters made visible. */
internal fun displayText(full: String): String = visibleEscapes(
    if (full.length <=
        MAX_CELL_CHARS
    ) {
        full
    } else {
        cutAt(full, MAX_CELL_CHARS) + "…"
    },
)

/**
 * Tooltip text for [full]: HTML with every `&`, `<` and `>` of the data escaped, so only the `<html>`/`<br>` tags that
 * this function writes are markup. Never pass data to a tooltip any other way.
 */
internal fun tooltipHtml(full: String): String =
    "<html>" + StringUtil.escapeXmlEntities(visibleEscapes(cutAt(full, MAX_TOOLTIP_CHARS), keepNewlines = true)).replace("\n", "<br>") +
        "</html>"
