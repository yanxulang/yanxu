//! 字节码虚拟机的可重复微基准。
//!
//! 解析、编译与字节码 VM 执行阶段分开计时，避免把一次性前端成本混入运行时
//! 观察。该入口主要用于版本回归观察，不把易波动的绝对时间写成测试断言。

use crate::bytecode;
use crate::vm::Vm;
use std::hint::black_box;
use std::time::{Duration, Instant};

const SOURCE: &str = r#"
    法 阶乘（值：数）：数 则
        若 值 不大于 1 则 归 1；终
        归 值 乘 阶乘（值 减 1）；
    终
    令 总和：数 为 0；令 次：数 为 0；
    当 次 小于 200 则
        置 总和 为 总和 加 阶乘（8）；
        置 次 为 次 加 1；
    终
    言 总和；
"#;

#[derive(Debug, Clone)]
pub struct BenchmarkReport {
    pub iterations: usize,
    pub parse_time: Duration,
    pub compile_time: Duration,
    pub vm_time: Duration,
    pub output: Vec<String>,
}

impl BenchmarkReport {
    pub fn vm_per_iteration_ms(&self) -> f64 {
        (self.vm_time.as_secs_f64() * 1_000.0) / (self.iterations.max(1) as f64)
    }
}

pub fn compare(iterations: usize) -> Result<BenchmarkReport, String> {
    if iterations == 0 {
        return Err("基准轮数须大于零".into());
    }

    let started = Instant::now();
    let statements = crate::parse_named(SOURCE, "<内建基准>").map_err(|error| error.to_string())?;
    let parse_time = started.elapsed();

    let started = Instant::now();
    let chunk = bytecode::compile(&statements).map_err(|error| error.to_string())?;
    let compile_time = started.elapsed();

    let started = Instant::now();
    let mut vm_output = Vec::new();
    for _ in 0..iterations {
        let mut vm = Vm::silent();
        black_box(
            vm.execute(black_box(&chunk))
                .map_err(|error| error.to_string())?,
        );
        vm_output = vm.take_output();
    }
    let vm_time = started.elapsed();

    Ok(BenchmarkReport {
        iterations,
        parse_time,
        compile_time,
        vm_time,
        output: vm_output,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn benchmark_runs_vm_consistently() {
        let report = compare(1).unwrap();
        assert_eq!(report.output, ["8064000"]);
        assert!(report.vm_per_iteration_ms().is_finite());
    }
}
