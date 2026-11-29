use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;

#[derive(Debug, Clone)]
pub enum RespValue {
    Simple(String),
    Error,
    Integer,
    Bulk(Option<Vec<u8>>),
    Array(Option<Vec<RespValue>>),
}

impl RespValue {
    pub fn as_str(&self) -> Option<&str> {
        match self {
            RespValue::Simple(s) => Some(s),
            RespValue::Bulk(Some(b)) => std::str::from_utf8(b).ok(),
            _ => None,
        }
    }
}

#[derive(Debug, Clone)]
pub struct RedisAddr {
    pub host: String,
    pub port: u16,
    pub db: Option<u8>,
}

impl RedisAddr {
    pub fn parse(url: &str) -> Self {
        let stripped = url.strip_prefix("redis://").unwrap_or(url);
        let (host_port, db) = match stripped.split_once('/') {
            Some((hp, db_str)) => (hp, db_str.parse::<u8>().ok()),
            None => (stripped, None),
        };
        // Drop optional auth segment if someone puts user:pass@host:port.
        let hp = host_port.rsplit('@').next().unwrap_or(host_port);
        let (host, port) = match hp.rsplit_once(':') {
            Some((h, p)) => (h.to_owned(), p.parse::<u16>().unwrap_or(6379)),
            None => (hp.to_owned(), 6379),
        };
        Self {
            host: if host.is_empty() { "127.0.0.1".into() } else { host },
            port,
            db: db.filter(|&d| d != 0),
        }
    }

    pub fn socket_addr(&self) -> String {
        format!("{}:{}", self.host, self.port)
    }
}

struct Conn {
    reader: BufReader<tokio::net::tcp::OwnedReadHalf>,
    writer: tokio::net::tcp::OwnedWriteHalf,
}

impl Conn {
    async fn connect(addr: &RedisAddr) -> std::io::Result<Self> {
        let stream = tokio::time::timeout(
            Duration::from_secs(3),
            TcpStream::connect(addr.socket_addr()),
        )
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "redis connect timeout"))??;
        let _ = stream.set_nodelay(true);
        let (rd, wr) = stream.into_split();
        let mut conn = Self {
            reader: BufReader::new(rd),
            writer: wr,
        };
        if let Some(db) = addr.db {
            let db_s = db.to_string();
            conn.send_cmd(&["SELECT", &db_s]).await?;
            let _ = conn.read_value().await?;
        }
        Ok(conn)
    }

    async fn send_cmd(&mut self, args: &[&str]) -> std::io::Result<()> {
        use std::io::Write;
        let mut buf = Vec::with_capacity(64);
        let _ = write!(buf, "*{}\r\n", args.len());
        for arg in args {
            let _ = write!(buf, "${}\r\n{}\r\n", arg.len(), arg);
        }
        self.writer.write_all(&buf).await?;
        self.writer.flush().await
    }

    async fn read_value(&mut self) -> std::io::Result<RespValue> {
        let mut line = String::new();
        let n = self.reader.read_line(&mut line).await?;
        if n == 0 {
            return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "redis eof"));
        }
        let line = line.trim_end_matches(&['\r', '\n'][..]);
        let (prefix, rest) = line.split_at(1);
        match prefix {
            "+" => Ok(RespValue::Simple(rest.to_owned())),
            "-" => Ok(RespValue::Error),
            ":" => {
                let _ = rest.parse::<i64>().map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, e)
                })?;
                Ok(RespValue::Integer)
            }
            "$" => {
                let len = rest.parse::<isize>().map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, e)
                })?;
                if len < 0 {
                    return Ok(RespValue::Bulk(None));
                }
                let mut buf = vec![0u8; len as usize];
                self.reader.read_exact(&mut buf).await?;
                let mut crlf = [0u8; 2];
                self.reader.read_exact(&mut crlf).await?;
                Ok(RespValue::Bulk(Some(buf)))
            }
            "*" => {
                let count = rest.parse::<isize>().map_err(|e| {
                    std::io::Error::new(std::io::ErrorKind::InvalidData, e)
                })?;
                if count < 0 {
                    return Ok(RespValue::Array(None));
                }
                let mut out = Vec::with_capacity(count as usize);
                for _ in 0..count {
                    out.push(Box::pin(self.read_value()).await?);
                }
                Ok(RespValue::Array(Some(out)))
            }
            _ => Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                format!("unexpected resp prefix: {prefix}"),
            )),
        }
    }
}

pub struct RedisClient {
    addr: RedisAddr,
}

impl RedisClient {
    pub fn new(addr: RedisAddr) -> Self {
        Self { addr }
    }

    pub async fn psubscribe_loop<F>(&self, pattern: &str, mut on_msg: F)
    where
        F: FnMut(String, String) + Send,
    {
        loop {
            if let Ok(mut conn) = Conn::connect(&self.addr).await {
                if conn.send_cmd(&["PSUBSCRIBE", pattern]).await.is_ok() {
                    while let Ok(val) = conn.read_value().await {
                        if let RespValue::Array(Some(items)) = val {
                            if items.len() == 4 && items[0].as_str() == Some("pmessage") {
                                if let (Some(ch), Some(payload)) =
                                    (items[2].as_str(), items[3].as_str())
                                {
                                    on_msg(ch.to_owned(), payload.to_owned());
                                }
                            }
                        }
                    }
                }
            }
            tokio::time::sleep(Duration::from_millis(500)).await; // Wait briefly before reconnecting if Redis drops the socket.
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_redis_urls() {
        let a = RedisAddr::parse("redis://redis:6379/0");
        assert_eq!(a.host, "redis");
        assert_eq!(a.port, 6379);
        assert_eq!(a.db, None);

        let b = RedisAddr::parse("redis://:secret@127.0.0.1:6380/2");
        assert_eq!(b.host, "127.0.0.1");
        assert_eq!(b.port, 6380);
        assert_eq!(b.db, Some(2));
    }
}
