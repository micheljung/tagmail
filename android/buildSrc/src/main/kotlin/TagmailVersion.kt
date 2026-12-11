/**
 * Android version from the Tagmail release version (`-Ptagmail.version`).
 *
 * `versionCode = ((major*1000 + minor)*1000 + patch)*100 + N` for a numeric
 * pre-release `X.Y.Z-N` (N <= 98), or `+ 99` for a final `X.Y.Z`, so a final
 * always outranks its pre-releases. Unset means a local build: `0.0.0-dev`,
 * `versionCode` 1, no shape check.
 */
object TagmailVersion {
    const val DEV_NAME = "0.0.0-dev"
    const val DEV_CODE = 1
    const val MAX_PRERELEASE = 98

    private val SHAPE = Regex("""(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(?:-(0|[1-9]\d*))?""")

    fun name(version: String?): String = version ?: DEV_NAME

    fun code(version: String?): Int {
        if (version == null) return DEV_CODE
        val m = SHAPE.matchEntire(version)
            ?: throw IllegalArgumentException("tagmail.version '$version' is not X.Y.Z or X.Y.Z-N")
        val (major, minor, patch) = m.groupValues.subList(1, 4).map { it.toLong() }
        val pre = m.groupValues[4].takeIf { it.isNotEmpty() }?.toLong()
        require(minor < 1000 && patch < 1000) { "tagmail.version '$version': minor and patch must be < 1000" }
        require(pre == null || pre <= MAX_PRERELEASE) {
            "tagmail.version '$version': pre-release number > $MAX_PRERELEASE cannot get a versionCode"
        }
        val code = ((major * 1000 + minor) * 1000 + patch) * 100 + (pre ?: 99)
        require(code <= Int.MAX_VALUE) { "tagmail.version '$version' is too large for a versionCode" }
        return code.toInt()
    }
}
