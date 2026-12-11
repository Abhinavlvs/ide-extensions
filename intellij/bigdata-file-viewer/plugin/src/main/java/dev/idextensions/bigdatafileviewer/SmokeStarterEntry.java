package dev.idextensions.bigdatafileviewer;

import com.intellij.openapi.application.ApplicationStarter;
import java.util.List;

/**
 * Entry point of the developer and CI command {@code bdfv-smoke} (see {@link SmokeStarter} and
 * {@code scripts/e2e-smoke.sh}). Written in Java on purpose: it overrides only the two methods it needs and so
 * references nothing that older IDE builds lack.
 */
public final class SmokeStarterEntry implements ApplicationStarter {
    @Override
    public int getRequiredModality() {
        // Not on the EDT: the thread blocks until the smoke run is over; the run hops to the EDT where needed.
        return ApplicationStarter.NOT_IN_EDT;
    }

    @Override
    public void main(List<String> args) {
        SmokeStarter.main(args);
    }
}
