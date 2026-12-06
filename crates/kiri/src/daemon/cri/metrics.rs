//! ListMetricDescriptors and ListPodSandboxMetrics: the pod and container
//! stats Kiri already gathers, under cAdvisor's metric names (what the
//! kubelet's `/metrics/cadvisor` serves when it reads them from the CRI).

use super::pb;

/// (name, help, counter) of each metric, with the label keys every one has.
const METRICS: [(&str, &str, bool); 4] = [
    ("container_cpu_usage_seconds_total", "Cumulative cpu time consumed in seconds.", true),
    ("container_memory_usage_bytes", "Current memory usage in bytes, including all memory regardless of when it was accessed", false),
    ("container_memory_working_set_bytes", "Current working set in bytes.", false),
    ("container_memory_rss", "Size of RSS in bytes.", false),
];
const NET_METRICS: [(&str, &str); 4] = [
    ("container_network_receive_bytes_total", "Cumulative count of bytes received"),
    ("container_network_receive_errors_total", "Cumulative count of errors encountered while receiving"),
    ("container_network_transmit_bytes_total", "Cumulative count of bytes transmitted"),
    ("container_network_transmit_errors_total", "Cumulative count of errors encountered while transmitting"),
];
const LABELS: [&str; 4] = ["container", "id", "pod", "namespace"];
const NET_LABELS: [&str; 5] = ["container", "id", "pod", "namespace", "interface"];

pub fn descriptors() -> Vec<pb::MetricDescriptor> {
    let d = |name: &str, help: &str, keys: &[&str]| pb::MetricDescriptor { name: name.into(), help: help.into(), label_keys: keys.iter().map(|k| (*k).to_owned()).collect() };
    METRICS.iter().map(|(n, h, _)| d(n, h, &LABELS)).chain(NET_METRICS.iter().map(|(n, h)| d(n, h, &NET_LABELS))).collect()
}

fn metric(name: &str, ts: i64, counter: bool, labels: &[String], value: u64) -> pb::Metric {
    pb::Metric {
        name: name.into(),
        timestamp: ts,
        metric_type: if counter { pb::MetricType::Counter } else { pb::MetricType::Gauge } as i32,
        label_values: labels.to_vec(),
        value: Some(pb::UInt64Value { value }),
    }
}

/// cpu, memory working set, usage and rss, when the stats have them.
fn resource_metrics(cpu: Option<&pb::CpuUsage>, mem: Option<&pb::MemoryUsage>, labels: &[String]) -> Vec<pb::Metric> {
    let mut out = Vec::new();
    let v = |x: &Option<pb::UInt64Value>| x.as_ref().map(|v| v.value);
    if let Some(n) = cpu.and_then(|c| v(&c.usage_core_nano_seconds)) {
        // The CRI value is whole seconds: cAdvisor's float does not fit a UInt64Value.
        out.push(metric(METRICS[0].0, cpu.map_or(0, |c| c.timestamp), true, labels, n / 1_000_000_000));
    }
    if let Some(m) = mem {
        for (i, x) in [&m.usage_bytes, &m.working_set_bytes, &m.rss_bytes].into_iter().enumerate() {
            if let Some(n) = v(x) {
                out.push(metric(METRICS[i + 1].0, m.timestamp, false, labels, n));
            }
        }
    }
    out
}

/// One pod's metrics from its stats: the pod's own (container label "POD",
/// as cAdvisor names the sandbox) and each container's.
pub fn of_pod(s: &pb::PodSandboxStats) -> pb::PodSandboxMetrics {
    let attrs = s.attributes.clone().unwrap_or_default();
    let meta = attrs.metadata.unwrap_or_default();
    let labels = |container: &str, id: &str| vec![container.to_owned(), id.to_owned(), meta.name.clone(), meta.namespace.clone()];
    let linux = s.linux.clone().unwrap_or_default();
    let pod_labels = labels("POD", &attrs.id);
    let mut metrics = resource_metrics(linux.cpu.as_ref(), linux.memory.as_ref(), &pod_labels);
    if let Some(net) = &linux.network {
        for i in net.default_interface.iter().chain(net.interfaces.iter()) {
            let mut l = pod_labels.clone();
            l.push(i.name.clone());
            for (k, x) in [&i.rx_bytes, &i.rx_errors, &i.tx_bytes, &i.tx_errors].into_iter().enumerate() {
                if let Some(x) = x {
                    metrics.push(metric(NET_METRICS[k].0, net.timestamp, true, &l, x.value));
                }
            }
        }
    }
    let container_metrics = linux
        .containers
        .iter()
        .map(|c| {
            let a = c.attributes.clone().unwrap_or_default();
            let name = a.metadata.map(|m| m.name).unwrap_or_default();
            pb::ContainerMetrics { container_id: a.id.clone(), metrics: resource_metrics(c.cpu.as_ref(), c.memory.as_ref(), &labels(&name, &a.id)) }
        })
        .collect();
    pb::PodSandboxMetrics { pod_sandbox_id: attrs.id, metrics, container_metrics }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pod_and_container_metrics() {
        let u = |v| Some(pb::UInt64Value { value: v });
        let ctr = pb::ContainerStats {
            attributes: Some(pb::ContainerAttributes { id: "c1".into(), metadata: Some(pb::ContainerMetadata { name: "web".into(), attempt: 0 }), ..Default::default() }),
            cpu: Some(pb::CpuUsage { timestamp: 5, usage_core_nano_seconds: u(3_000_000_000), ..Default::default() }),
            memory: Some(pb::MemoryUsage { timestamp: 5, working_set_bytes: u(10), usage_bytes: u(12), rss_bytes: u(8), ..Default::default() }),
            ..Default::default()
        };
        let s = pb::PodSandboxStats {
            attributes: Some(pb::PodSandboxAttributes { id: "p1".into(), metadata: Some(pb::PodSandboxMetadata { name: "pod".into(), namespace: "ns".into(), ..Default::default() }), ..Default::default() }),
            linux: Some(pb::LinuxPodSandboxStats { cpu: ctr.cpu, memory: ctr.memory, containers: vec![ctr], ..Default::default() }),
            windows: None,
        };
        let m = of_pod(&s);
        assert_eq!(m.pod_sandbox_id, "p1");
        assert_eq!(m.metrics.len(), 4);
        assert_eq!(m.metrics[0].label_values, ["POD", "p1", "pod", "ns"]);
        assert_eq!((m.metrics[0].metric_type, m.metrics[0].value.as_ref().unwrap().value), (pb::MetricType::Counter as i32, 3));
        let c = &m.container_metrics[0];
        assert_eq!((c.container_id.as_str(), c.metrics[2].name.as_str(), c.metrics[2].value.as_ref().unwrap().value), ("c1", "container_memory_working_set_bytes", 10));
        assert_eq!(c.metrics[2].label_values[0], "web");
        // Every metric has a descriptor with as many label keys as it has values.
        let d = descriptors();
        for x in m.metrics.iter().chain(&c.metrics) {
            assert_eq!(d.iter().find(|d| d.name == x.name).unwrap().label_keys.len(), x.label_values.len());
        }
    }
}
