/*
 * Advisory latency probe for the upstream Java Nacos client.
 *
 * Runs the same logical operations as the Rust SDK latency probe, creating a
 * fresh client per operation so cold-start costs are comparable. Reports both
 * total wall time and the split between client initialization and the operation.
 *
 * Usage:
 *   java -cp <classpath> ClientLatencyProbe <serverAddr> <username> <password> <out.tsv>
 */
import com.alibaba.nacos.api.NacosFactory;
import com.alibaba.nacos.api.config.ConfigService;
import com.alibaba.nacos.api.naming.NamingFactory;
import com.alibaba.nacos.api.naming.NamingService;
import com.alibaba.nacos.api.naming.pojo.Instance;

import java.io.BufferedWriter;
import java.nio.file.Files;
import java.nio.file.Paths;
import java.util.Arrays;
import java.util.Properties;

public class ClientLatencyProbe {
    private static final String GROUP = "DEFAULT_GROUP";
    private static final long READ_TIMEOUT_MS = 5000L;

    private static Properties props(String serverAddr, String username, String password) {
        Properties p = new Properties();
        p.put("serverAddr", serverAddr);
        p.put("username", username);
        p.put("password", password);
        p.put("contextPath", "/nacos");
        return p;
    }

    private static final class Timer {
        long initDone = -1;
        void markInitDone() { initDone = System.nanoTime(); }
    }

    private static void measure(BufferedWriter out, String step, Op op) throws Exception {
        long start = System.nanoTime();
        Timer timer = new Timer();
        String status = "OK";
        try {
            op.run(timer);
        } catch (Exception e) {
            status = "ERR:" + e.getClass().getSimpleName();
        }
        long end = System.nanoTime();
        long total = (end - start) / 1_000_000L;
        long init = timer.initDone > 0 ? (timer.initDone - start) / 1_000_000L : total;
        long work = timer.initDone > 0 ? (end - timer.initDone) / 1_000_000L : 0;
        out.write("java\t" + step + "\t" + status + "\t" + total + "\t" + init + "\t" + work + "\n");
        System.out.println("[java] " + step + ": " + status + " total=" + total + "ms init=" + init + "ms op=" + work + "ms");
    }

    interface Op {
        void run(Timer timer) throws Exception;
    }

    public static void main(String[] args) throws Exception {
        if (args.length < 4) {
            System.err.println("usage: ClientLatencyProbe <serverAddr> <username> <password> <out.tsv>");
            System.exit(2);
        }
        String serverAddr = args[0];
        String username = args[1];
        String password = args[2];
        String outPath = args[3];
        Properties p = props(serverAddr, username, password);
        String suffix = String.valueOf(System.nanoTime() % 100000000L);
        String textId = "java-probe-text-" + suffix;
        String jsonId = "java-probe-json-" + suffix;
        String service = "java-probe-svc-" + suffix;

        try (BufferedWriter out = Files.newBufferedWriter(Paths.get(outPath))) {
            out.write("client\tstep\tstatus\telapsed_ms\tinit_ms\top_ms\n");
            measure(out, "config-publish-text", t -> {
                ConfigService cs = NacosFactory.createConfigService(p);
                t.markInitDone();
                cs.publishConfig(textId, GROUP, "storage-probe-v1");
                cs.shutDown();
            });
            measure(out, "config-get-text", t -> {
                ConfigService cs = NacosFactory.createConfigService(p);
                t.markInitDone();
                String v = cs.getConfig(textId, GROUP, READ_TIMEOUT_MS);
                cs.shutDown();
                if (!"storage-probe-v1".equals(v)) {
                    throw new IllegalStateException("unexpected content: " + v);
                }
            });
            measure(out, "config-publish-json", t -> {
                ConfigService cs = NacosFactory.createConfigService(p);
                t.markInitDone();
                cs.publishConfig(jsonId, GROUP, "{\"k\":\"v2\"}");
                cs.shutDown();
            });
            measure(out, "config-get-json", t -> {
                ConfigService cs = NacosFactory.createConfigService(p);
                t.markInitDone();
                String v = cs.getConfig(jsonId, GROUP, READ_TIMEOUT_MS);
                cs.shutDown();
                if (!"{\"k\":\"v2\"}".equals(v)) {
                    throw new IllegalStateException("unexpected content: " + v);
                }
            });
            measure(out, "config-remove", t -> {
                ConfigService cs = NacosFactory.createConfigService(p);
                t.markInitDone();
                cs.removeConfig(jsonId, GROUP);
                cs.shutDown();
            });
            measure(out, "instance-register", t -> {
                NamingService ns = NamingFactory.createNamingService(p);
                t.markInitDone();
                Instance inst = new Instance();
                inst.setIp("10.98.0.1");
                inst.setPort(19011);
                inst.setClusterName("DEFAULT");
                inst.setEphemeral(true);
                inst.setWeight(2.0);
                ns.registerInstance(service, GROUP, inst);
                ns.shutDown();
            });
            measure(out, "instance-list", t -> {
                NamingService ns = NamingFactory.createNamingService(p);
                t.markInitDone();
                int count = ns.getAllInstances(service, GROUP, Arrays.asList("DEFAULT"), false).size();
                ns.shutDown();
                if (count != 1) {
                    throw new IllegalStateException("unexpected instance count: " + count);
                }
            });
            measure(out, "instance-deregister", t -> {
                NamingService ns = NamingFactory.createNamingService(p);
                t.markInitDone();
                ns.deregisterInstance(service, GROUP, "10.98.0.1", 19011, "DEFAULT");
                ns.shutDown();
            });
        }
    }
}
