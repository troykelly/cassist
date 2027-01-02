// SPDX-License-Identifier: Apache-2.0
package app.cassist.android;

import static org.junit.Assert.assertThrows;

import org.junit.Test;

public final class PlayerSourceSetTest {
    @Test public void playerDoesNotCompileTheOfflineProbeLauncher() throws ClassNotFoundException {
        ClassLoader loader = getClass().getClassLoader();
        Class.forName("app.cassist.android.MainActivity", false, loader);
        assertThrows(ClassNotFoundException.class,
                () -> Class.forName("app.cassist.android.SimulationActivity", false, loader));
    }
}
