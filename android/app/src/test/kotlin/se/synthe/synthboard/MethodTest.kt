package se.synthe.synthboard

import android.content.Context
import androidx.test.core.app.ApplicationProvider
import androidx.test.ext.junit.runners.AndroidJUnit4
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.annotation.Config
import org.xmlpull.v1.XmlPullParser

private const val ANDROID = "http://schemas.android.com/apk/res/android"

/** What the keyboard tells Android of itself: a device that ships it must find it without being told. */
@RunWith(AndroidJUnit4::class)
@Config(sdk = [35])
class MethodTest {
    private val context = ApplicationProvider.getApplicationContext<Context>()

    @Test
    fun android_is_told_of_french_and_english_keyboards_and_may_choose_this_one() {
        val parser = context.resources.getXml(R.xml.method)
        val languages = mutableListOf<String>()
        var isDefault = false
        while (parser.next() != XmlPullParser.END_DOCUMENT) {
            if (parser.eventType != XmlPullParser.START_TAG) continue
            when (parser.name) {
                "input-method" -> isDefault = parser.getAttributeBooleanValue(ANDROID, "isDefault", false)
                "subtype" -> {
                    assertEquals("keyboard", parser.getAttributeValue(ANDROID, "imeSubtypeMode"))
                    assertTrue(parser.getAttributeBooleanValue(ANDROID, "isAsciiCapable", false))
                    languages += parser.getAttributeValue(ANDROID, "languageTag")
                }
            }
        }
        // Android enables a keyboard of the system by itself for the system's language, or else for English.
        assertEquals(listOf("fr", "en"), languages)
        assertTrue(isDefault)
    }
}
